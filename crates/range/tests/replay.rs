//! Range replay of Metis test vector `spec/testvectors/source-history.tar.gz`
//! (heights 1..=5 from Genesis, with a source switch at 4), of the Metis
//! revision `Cargo.lock` pins.
use alloy_primitives::B256;
use alloy_sol_types::SolValue;
use anyhow::{Context, Result};
use metis_aggregation::{
    AggregationInput, Fact, HistoryWitness, SignatureJournal, aggregate, authenticate_history,
    history::checkpoint_id, witness,
};
use metis_da::DaPublicValues;
use metis_da_blob::manifest::{BatchManifest, ReplayAccumulator};
use metis_protocol::{
    DACodecVersion, ProtocolVersion,
    normal::ReplayInputs,
    proof_artifact::initial_replay_commitment,
    signature_batch::{SignaturePublicValues, initial_auth_list_commitment},
};
use metis_range::{RangeInput, RangeOutput, Start, archive::Archive, replay};
use metis_signature::{HeightInput, SIGNATURE_PROOF_VERSION, SignatureInput};
use ssz::Decode;
use std::{path::Path, sync::OnceLock};

const LAST: u64 = 5;
/// The parent of the second range: the witness of 4 opens the L1 source leaf.
const SPLIT: u64 = 3;

fn archive() -> &'static Archive {
    static ARCHIVE: OnceLock<Archive> = OnceLock::new();
    ARCHIVE.get_or_init(|| {
        Archive::open(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/source-history.tar.gz"),
        )
        .unwrap()
    })
}

fn batch() -> B256 {
    B256::repeat_byte(0xba)
}

/// The protocol version of the archive's records: the last of its schedule.
fn version(a: &Archive) -> Result<ProtocolVersion> {
    Ok(a.schedule()?.open()?.version)
}

/// The replay accumulator and the obligations commitment the Batch of the
/// archive's heights `1..=LAST` starts from.
fn initial(a: &Archive) -> Result<(B256, B256)> {
    let (network, parent) = (a.config()?.instance, a.genesis_head()?.block_id.into());
    Ok((
        initial_replay_commitment(network, 1, LAST, parent),
        initial_auth_list_commitment(network, version(a)?, 1, LAST, parent),
    ))
}

fn a0() -> Result<(B256, B256)> {
    initial(archive())
}

/// Some accumulator and obligations commitment in the middle of a Batch.
fn middle() -> (B256, B256) {
    (B256::repeat_byte(1), B256::repeat_byte(2))
}

fn input(
    start: Start,
    heights: std::ops::RangeInclusive<u64>,
    before: (B256, B256),
) -> Result<RangeInput<'static>> {
    let a = archive();
    Ok(RangeInput {
        config: a.config()?,
        schedule: a.schedule()?,
        batch: batch(),
        accumulator_before: before.0,
        auth_before: before.1,
        start,
        heights: heights.map(|h| a.height(h)).collect::<Result<_>>()?,
    })
}

/// The second range, resumed after `SPLIT`, with the pending History supplied again.
fn resumed(before: (B256, B256)) -> Result<RangeInput<'static>> {
    let a = archive();
    let (parent, pending_history) = a.replay_to(SPLIT)?;
    assert!(
        parent.pending().is_some(),
        "vector has no pending source at the split"
    );
    let mut input = input(a.start_after(SPLIT, &parent)?, SPLIT + 1..=LAST, before)?;
    assert!(input.heights[0].history.is_none());
    input.heights[0].history = pending_history;
    Ok(input)
}

/// L1 evidence files of an archive, oldest first, each as a History.
fn evidence(a: &Archive, names: &[&str]) -> Vec<serde_json::Value> {
    names
        .iter()
        .map(|name| {
            let json: serde_json::Value = serde_json::from_slice(a.read(name).unwrap()).unwrap();
            if json["Evidence"].is_null() {
                serde_json::json!({ "Evidence": json })
            } else {
                json
            }
        })
        .collect()
}

fn finalized(history: &serde_json::Value) -> &serde_json::Value {
    &history["Evidence"]["light"]["data"]["finalized_header"]
}

/// The witness authenticating `facts` under the newest of these histories as
/// the checkpoint: its light-client header, the execution headers down to the
/// oldest history's block, and the Beacon headers down to the oldest fact's.
fn history_of(evidence: &[serde_json::Value], facts: &[Vec<u8>]) -> Result<HistoryWitness> {
    let checkpoint = witness::checkpoint(
        finalized(evidence.last().unwrap()),
        B256::repeat_byte(0x41),
        B256::repeat_byte(0x42),
        1,
        4,
    )?;
    let mut headers = Vec::new();
    for e in evidence.iter().rev() {
        headers.push(witness::execution_header_rlp(&e["Evidence"]["header"])?);
        for h in e["Execution"].as_array().into_iter().flatten() {
            headers.push(witness::execution_header_rlp(h)?);
        }
    }

    let known: Vec<_> = evidence
        .iter()
        .flat_map(|e| {
            std::iter::once(&finalized(e)["beacon"])
                .chain(e["Beacon"].as_array().into_iter().flatten())
        })
        .map(|h| witness::beacon_header(h).unwrap())
        .collect();
    let oldest = Fact::decode(facts.first().context("no fact")?)?;
    let mut ancestors = Vec::new();
    let mut root = B256::from(checkpoint.header.root());
    let mut parent = B256::from(checkpoint.header.parent_root);
    while root != oldest.beacon {
        let header = known
            .iter()
            .find(|h| h.root() == parent)
            .expect("a Beacon header of the archive");
        (root, parent) = (parent, header.parent_root.into());
        ancestors.push(header.clone());
    }

    Ok(HistoryWitness {
        checkpoint,
        headers,
        ancestors,
    })
}

/// The Genesis source, then the History of heights 1 and 2.
const SOURCES: [&str; 3] = ["evidence.json", "1.history.json", "2.history.json"];

fn history(facts: &[Vec<u8>]) -> Result<HistoryWitness> {
    history_of(&evidence(archive(), &SOURCES), facts)
}

fn whole() -> &'static RangeOutput {
    static WHOLE: OnceLock<RangeOutput> = OnceLock::new();
    WHOLE.get_or_init(|| {
        replay(&input(archive().genesis().unwrap(), 1..=LAST, a0().unwrap()).unwrap()).unwrap()
    })
}

/// The replay runs no light client: it reads a source's finalized header and
/// execution header only, and still binds the source's fields to that
/// execution header.
#[test]
fn sources_bound_to_execution_headers() -> Result<()> {
    let a = archive();
    let run = |change: &dyn Fn(&mut serde_json::Value)| -> Result<RangeOutput> {
        let mut evidence =
            metis_range::bare_evidence(&serde_json::from_slice(a.read("evidence.json")?)?);
        assert!(evidence["bootstrap"].is_null() && evidence["updates"].is_null());
        change(&mut evidence);
        let start = Start::Genesis {
            head: ssz::Encode::as_ssz_bytes(&a.genesis_head()?),
            evidence: evidence.to_string(),
        };
        replay(&input(start, 1..=1, a0()?)?)
    };
    let honest = run(&|_| {})?;
    for field in [
        "stateRoot",
        "number",
        "timestamp",
        "baseFeePerGas",
        "excessBlobGas",
    ] {
        assert!(
            run(&|e| e["header"][field] = "0x11".into()).is_err(),
            "accepted a changed {field}"
        );
    }

    // Whether the source is finalized history is not the replay's to tell:
    // another Beacon header over the same body is replayed, and committed as
    // another fact, which aggregation rejects under the checkpoint
    // (`facts_authenticate_under_a_checkpoint`).
    let other = run(&|e| {
        e["light"]["data"]["finalized_header"]["beacon"]["state_root"] =
            format!("{}", B256::repeat_byte(9)).into()
    })?;
    assert_ne!(other.facts[0], honest.facts[0]);
    assert_eq!(other.facts[0][40..], honest.facts[0][40..]);
    Ok(())
}

/// The signature program's input for the archive's heights `1..=LAST`, to
/// prove the journal whose obligations commitment is `auth`.
fn signature_input(a: &Archive, out: &RangeOutput, auth: B256) -> Result<SignatureInput> {
    let v = &out.public_values;
    Ok(SignatureInput {
        schedule: a.schedule()?,
        journal: SignaturePublicValues {
            network_instance_id: v.network,
            protocol_version: version(a)?,
            signature_proof_version: SIGNATURE_PROOF_VERSION,
            start_height: 1,
            end_height: LAST,
            parent_block_id: v.parent.consensusBlockID,
            last_block_id: v.post.consensusBlockID,
            auth_list_commitment: auth,
        }
        .encode()
        .to_vec(),
        heights: (1..=LAST)
            .map(|h| HeightInput::from_signed_record(a.read(&format!("{h}.ssz"))?))
            .collect::<Result<_>>()?,
    })
}

/// The unsigned record of height `h`.
fn record(a: &Archive, h: u64) -> Result<ReplayInputs> {
    Ok(ReplayInputs::from_ssz_bytes(&a.height(h)?.record).unwrap())
}

/// The execution times of the first and last record of the archive.
fn times(a: &Archive) -> Result<(u64, u64)> {
    let time = |h| anyhow::Ok(record(a, h)?.body.context.execution_time);
    Ok((time(1)?, time(LAST)?))
}

/// One range over the whole Batch ends at the archive head. Its accumulator
/// is the replay commitment and its obligations commitment the
/// `authListCommitment` Metis computes over the same records, and the
/// signature program proves the signatures of exactly those obligations.
#[test]
fn whole_batch() -> Result<()> {
    let a = archive();
    let out = whole();
    let v = &out.public_values;
    let head: serde_json::Value = serde_json::from_slice(a.read("head.json")?)?;
    assert_eq!((v.startHeight, v.endHeight), (1, LAST));
    assert_eq!(v.parent.consensusHeight, 0);
    assert_eq!(
        v.post.consensusBlockID,
        serde_json::from_value::<B256>(head["BlockID"].clone())?
    );
    assert_eq!((v.accumulatorBefore, v.authBefore), a0()?);
    assert_eq!(v.network, a.config()?.instance);
    assert_eq!(v.configHash, a.config()?.hash());
    let opened = a.schedule()?.open()?;
    assert_eq!(
        (v.scheduleCommitment, v.protocolVersion),
        (opened.commitment, opened.version.0)
    );

    // Genesis source and the History of heights 1 and 2.
    assert_eq!(out.facts.len(), 3);
    assert!(out.facts.windows(2).all(|p| p[0] < p[1]));
    assert_eq!(
        v.historyFactsDigest,
        metis_aggregation::history_facts_digest(&out.facts)
    );

    // The DA side: Metis's accumulator over the same unsigned records ends
    // at both commitments.
    let (start_time, end_time) = times(a)?;
    let manifest = BatchManifest {
        network_instance_id: v.network,
        da_codec_version: DACodecVersion(1),
        auth_list_commitment: v.authAfter,
        start_height: 1,
        end_height: LAST,
        start_execution_time: start_time,
        end_execution_time: end_time,
        parent_block_id: v.parent.consensusBlockID,
        last_block_id: v.post.consensusBlockID,
        replay_commitment: v.accumulatorAfter,
        encoded_length: 1,
        blob_hashes_root: B256::ZERO,
    };
    let rules = opened.replay(v.network)?;
    let mut accumulator = ReplayAccumulator::with_schedule(&manifest, rules)?;
    for h in 1..=LAST {
        accumulator.push_replay(&record(a, h)?)?;
    }

    accumulator.finish()?;

    // Another obligations commitment is not the records'.
    let mut other = manifest.clone();
    other.auth_list_commitment = B256::repeat_byte(9);
    let mut accumulator = ReplayAccumulator::with_schedule(&other, rules)?;
    for h in 1..=LAST {
        accumulator.push_replay(&record(a, h)?)?;
    }

    assert!(accumulator.finish().is_err());

    // The signature side: the archive's signatures are of the obligations
    // the replay derived from the parent roles, and of no other list.
    let signatures = signature_input(a, out, v.authAfter)?;
    assert_eq!(
        metis_signature::verify(&signatures)?[..signatures.journal.len()],
        signatures.journal[..]
    );
    let other = signature_input(a, out, B256::repeat_byte(9))?;
    assert!(metis_signature::verify(&other).is_err());
    Ok(())
}

/// The replay runs under the rules of the schedule's version: a record that
/// names another protocol version or network is rejected, whatever it is
/// signed with, and so is a schedule that does not end at the records'
/// version.
#[test]
fn rejects_another_version() -> Result<()> {
    use ssz::Encode;
    let a = archive();
    let run = |change: &dyn Fn(&mut ReplayInputs)| -> Result<RangeOutput> {
        let mut input = input(a.genesis()?, 1..=1, a0()?)?;
        let mut record = ReplayInputs::from_ssz_bytes(&input.heights[0].record).unwrap();
        change(&mut record);
        input.heights[0].record = record.as_ssz_bytes().into();
        replay(&input)
    };
    run(&|_| {})?;
    for (what, change) in [
        (
            "protocol version",
            (&|r: &mut ReplayInputs| r.body.context.protocol_version.0 += 1)
                as &dyn Fn(&mut ReplayInputs),
        ),
        ("network", &|r| r.body.context.network_instance_id[0] ^= 1),
    ] {
        assert!(run(change).is_err(), "{what}");
    }

    // A later version activates before the record's execution time.
    let mut other = input(a.genesis()?, 1..=1, a0()?)?;
    let version = other.schedule.open()?.version.0;
    other.schedule.upgrades.push((1, version + 1));
    assert!(replay(&other).is_err());

    // One that activates after it: the proof would commit another schedule
    // and version, which is not the records'.
    let mut other = input(a.genesis()?, 1..=1, a0()?)?;
    other.schedule.upgrades.push((u64::MAX, version + 1));
    assert!(replay(&other).is_err());
    Ok(())
}

/// The obligations commitment is a fold from the given start: the same
/// heights from another start end elsewhere, and every height moves it.
#[test]
fn obligations_fold_from_the_given_start() -> Result<()> {
    use metis_protocol::signature_batch::append_auth_height;
    let a = archive();
    let whole = &whole().public_values;

    // Height by height, over the roots Metis derives from the records.
    let mut auth = a0()?.1;
    let mut steps = vec![auth];
    for h in 1..=LAST {
        auth = append_auth_height(auth, h, &record(a, h)?.auth_roots()?)?;
        steps.push(auth);
    }

    assert_eq!(auth, whole.authAfter);
    steps.sort();
    steps.dedup();
    assert_eq!(steps.len() as u64, LAST + 1);

    let other = replay(&input(a.genesis()?, 1..=LAST, (a0()?.0, middle().1))?)?;
    assert_eq!(other.public_values.authBefore, middle().1);
    assert_ne!(other.public_values.authAfter, whole.authAfter);

    // The start is committed as given and changes nothing else.
    assert_eq!(other.public_values.post, whole.post);
    assert_eq!(other.public_values.accumulatorAfter, whole.accumulatorAfter);
    Ok(())
}

/// Splitting the Batch at `SPLIT` gives two range proofs that chain into the
/// whole one, and the aggregation accepts them with the Batch's DA values
/// and signature journal.
#[test]
fn split_batch_aggregates() -> Result<()> {
    let a = archive();
    let whole = &whole().public_values;
    let first = replay(&input(a.genesis()?, 1..=SPLIT, a0()?)?)?;
    let (r1, _) = (&first.public_values, ());
    let second = replay(&resumed((r1.accumulatorAfter, r1.authAfter))?)?;
    let r2 = &second.public_values;
    assert_eq!(r1.post, r2.parent);
    assert_eq!(r1.parent, whole.parent);
    assert_eq!(r2.post, whole.post);
    assert_eq!(r2.accumulatorAfter, whole.accumulatorAfter);
    assert_eq!(r2.authAfter, whole.authAfter);
    assert_ne!(r1.authAfter, whole.authAfter);

    let (start_time, end_time) = times(a)?;
    let da = DaPublicValues {
        network: whole.network,
        scheduleCommitment: whole.scheduleCommitment,
        protocolVersion: whole.protocolVersion,
        daCodecVersion: 1,
        batch: batch(),
        startHeight: 1,
        endHeight: LAST,
        startExecutionTime: start_time,
        endExecutionTime: end_time,
        parentBlockId: whole.parent.consensusBlockID,
        lastBlockId: whole.post.consensusBlockID,
        replay: whole.accumulatorAfter,
        authListCommitment: whole.authAfter,
        blobCount: 1,
    };

    // The journal the signature program proves for the archive's records.
    let signatures = signature_input(a, self::whole(), whole.authAfter)?;
    let journal = metis_signature::verify(&signatures)?.to_vec();

    let input = AggregationInput {
        da_vkey: [1; 8],
        signature_vkey: [3; 8],
        range_vkey: [2; 8],
        instance: [0x11; 32],
        proof_config_hash: [0x22; 32],
        da: vec![da.abi_encode()],
        signatures: vec![journal],
        ranges: vec![r1.abi_encode(), r2.abi_encode()],
        facts: vec![first.facts.clone(), second.facts.clone()],
        history: history(&self::whole().facts)?,
    };
    let settlement = aggregate(&input, |_, _| {})?;
    let programs = &settlement.programs;
    let settlement = &settlement.values;
    let checkpoint = history(&self::whole().facts)?.checkpoint;
    assert_eq!(
        settlement.historyCheckpointID,
        checkpoint_id(
            checkpoint.network.into(),
            checkpoint.instance.into(),
            checkpoint.epoch,
            checkpoint.header.slot,
            checkpoint.header.root(),
            checkpoint.header.state_root.into(),
            checkpoint.version,
        )
    );
    assert_eq!(settlement.parent, whole.parent);
    assert_eq!(settlement.post, whole.post);
    assert_eq!(settlement.replayCommitment, whole.accumulatorAfter);
    assert_eq!(settlement.scheduleCommitment, whole.scheduleCommitment);
    assert_eq!(settlement.instance, B256::repeat_byte(0x11));
    assert_eq!(settlement.proofConfigHash, B256::repeat_byte(0x22));
    assert_eq!(programs.configHash, a.config()?.hash());

    // The range of the claim and the full publication word of the Batch.
    let range = B256::from_slice(
        &[1, LAST, start_time, end_time]
            .map(u64::to_be_bytes)
            .concat(),
    );
    assert_eq!(
        settlement.rangePublicationCommitment,
        metis_aggregation::range_publication_commitment(range, &[alloy_primitives::U256::from(1)])
    );

    // A second range that does not continue the first's obligations, and a
    // DA proof and signature journal under another protocol version, whose
    // initial commitment the range proofs do not start from.
    let loose = replay(&resumed((r1.accumulatorAfter, middle().1))?)?;
    let mut broken = input.clone();
    broken.ranges[1] = loose.public_values.abi_encode();
    assert!(aggregate(&broken, |_, _| {}).is_err());
    let mut broken = input.clone();
    let mut other = da.clone();
    other.protocolVersion += 1;
    broken.da[0] = other.abi_encode();
    let mut journal = SignatureJournal::decode(&input.signatures[0])?;
    journal.protocol_version = other.protocolVersion;
    broken.signatures[0] = journal.encode();
    assert!(aggregate(&broken, |_, _| {}).is_err());
    Ok(())
}

/// The facts of the archive's replay are authenticated along its real L1
/// chains, and only as those chains have them.
#[test]
fn facts_authenticate_under_a_checkpoint() -> Result<()> {
    let a = archive();
    let facts = &whole().facts;
    fn refs(facts: &[Vec<u8>]) -> Vec<&[u8]> {
        facts.iter().map(Vec::as_slice).collect()
    }
    let slots: Vec<u64> = facts
        .iter()
        .map(|f| Fact::decode(f).unwrap().slot)
        .collect();
    assert_eq!(slots, [16, 40, 48]);
    let full = history(facts)?;

    // Under the block of slot 48: the 32 execution headers down to the
    // oldest fact's, and the Beacon headers of the 31 blocks down to slot 16.
    assert_eq!(full.checkpoint.header.slot, 48);
    assert_eq!((full.headers.len(), full.ancestors.len()), (32, 31));
    authenticate_history(&full, &refs(facts))?;
    let rejects = |w: &HistoryWitness, facts: &[Vec<u8>], what: &str| {
        assert!(
            authenticate_history(w, &refs(facts)).is_err(),
            "accepted: {what}"
        );
    };

    // The checkpoint proves the parent of its bid's block, not the block it
    // bids on.
    let bid: serde_json::Value = serde_json::from_slice(a.read("bid.json")?)?;
    let hash = |key: &str| serde_json::from_value::<B256>(bid[key].clone()).unwrap();
    assert_eq!(
        B256::from(full.checkpoint.execution),
        hash("parent_block_hash")
    );
    assert_ne!(hash("block_hash"), hash("parent_block_hash"));
    assert_eq!(full.checkpoint.execution_branch.len(), 11);
    let mut w = full.clone();
    w.checkpoint.execution = hash("block_hash").0;
    rejects(&w, facts, "the bid's block");

    // An older checkpoint cannot authenticate a newer fact. It authenticates
    // the two facts it covers, the newer one as its own block.
    let evidence = evidence(a, &SOURCES);
    let w = history_of(&evidence[..2], facts)?;
    rejects(&w, facts, "fact newer than the checkpoint");
    authenticate_history(&w, &refs(&facts[..2]))?;

    // A fact naming another execution block, Beacon block or slot.
    for (at, what) in [(71, "execution hash"), (39, "Beacon root"), (7, "slot")] {
        for i in 0..facts.len() {
            let mut facts = facts.clone();
            facts[i][at] ^= 1;
            rejects(&full, &facts, what);
        }
    }

    // A broken or incomplete chain of execution headers.
    let mut w = full.clone();
    w.headers.swap(10, 11);
    rejects(&w, facts, "unlinked headers");
    let mut w = full.clone();
    w.headers.pop();
    rejects(&w, facts, "chain short of the oldest fact");
    let mut w = full.clone();
    w.headers.remove(0);
    rejects(&w, facts, "chain not starting at the checkpoint");

    // The same of Beacon headers.
    let mut w = full.clone();
    w.ancestors.swap(10, 11);
    rejects(&w, facts, "unlinked Beacon headers");
    let mut w = full.clone();
    w.ancestors.pop();
    rejects(&w, facts, "Beacon headers short of the oldest fact");

    // The checkpoint's execution block is bound to its Beacon block body.
    let mut w = full.clone();
    w.checkpoint.execution_branch[0][0] ^= 1;
    rejects(&w, facts, "execution branch");
    let mut w = full.clone();
    w.checkpoint.execution_branch.pop();
    rejects(&w, facts, "short execution branch");
    Ok(())
}

/// A resumed range must supply the pending source's History again, and must
/// claim the L1 source the parent CL state publishes.
#[test]
fn resume_checks() -> Result<()> {
    let before = middle();
    let mut input = resumed(before)?;
    input.heights[0].history = None;
    assert_eq!(
        replay(&input).unwrap_err().to_string(),
        "missing authenticated publication"
    );

    let mut input = resumed(before)?;
    let Start::Parent(resume) = &mut input.start else {
        unreachable!()
    };
    resume.published.slot += 1;
    assert!(replay(&input).is_err());

    let mut input = resumed(before)?;
    let Start::Parent(resume) = &mut input.start else {
        unreachable!()
    };
    resume.header[0] ^= 1;
    assert!(replay(&input).is_err());

    // The execution header is the one the parent header names: it gives the
    // execution height and state root of the parent.
    let mut input = resumed(before)?;
    let Start::Parent(resume) = &mut input.start else {
        unreachable!()
    };
    let at = resume.execution_header.len() - 1;
    resume.execution_header[at] ^= 1;
    assert_eq!(
        replay(&input).unwrap_err().to_string(),
        "parent execution header mismatch"
    );
    let mut input = resumed(before)?;
    let Start::Parent(resume) = &mut input.start else {
        unreachable!()
    };
    resume.execution_header.clear();
    assert!(replay(&input).is_err());
    Ok(())
}

/// A resumed range commits to its starting parent L1 anchor, as a Genesis range
/// does, besides the sources its History authenticates.
#[test]
fn resumed_range_keeps_parent_fact() -> Result<()> {
    let (parent, _) = archive().replay_to(SPLIT)?;
    let out = replay(&resumed(middle())?)?;
    let mut facts = vec![
        metis_range::fact(parent.published()),
        metis_range::fact(parent.pending().unwrap()),
    ];
    facts.sort();
    assert_eq!(out.facts, facts);
    assert_eq!(
        out.public_values.historyFactsDigest,
        metis_aggregation::history_facts_digest(&out.facts)
    );
    Ok(())
}

/// A range must start at the replay's next height and be replayed in order.
#[test]
fn rejects_out_of_order_heights() -> Result<()> {
    let mut input = input(archive().genesis()?, 1..=3, a0()?)?;
    input.heights.swap(1, 2);
    assert!(replay(&input).is_err());
    let mut input = self::input(archive().genesis()?, 2..=3, a0()?)?;
    input.heights.truncate(1);
    assert!(replay(&input).is_err());
    Ok(())
}

/// The openings a Metis node exports at each height of the archive
/// (`metis_getReplayParent`): the result header, the execution header it
/// names, the published L1 source leaf under the consensus root, and
/// L1Origin's latest record under the execution root.
fn exported_resume(
    parent: u64,
    replay: &metis_execution_stf::replay::RangeReplay,
) -> Result<Start> {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("data/source-history-resume.json"))?;
    let bytes = |v: &serde_json::Value| -> Result<Vec<u8>> {
        Ok(v.as_str()
            .context("not a string")?
            .parse::<alloy_primitives::Bytes>()?
            .to_vec())
    };
    let at = &all[parent.to_string()];
    let Start::Parent(mut resume) = archive().start_after(parent, replay)? else {
        unreachable!()
    };

    // The node serves the same result header and execution header as the
    // archive's records and witnesses give.
    assert_eq!(resume.header, bytes(&at["header"])?);
    assert_eq!(resume.execution_header, bytes(&at["executionHeader"])?);
    resume.source_frontier = bytes(&at["sourceFrontier"])?;
    resume.origin_nodes = at["originNodes"]
        .as_array()
        .context("no origin nodes")?
        .iter()
        .map(bytes)
        .collect::<Result<_>>()?;
    Ok(Start::Parent(resume))
}

/// A range resumed where no source is pending, whose heights supply no
/// History, still commits the L1 source its parent publishes. Without that
/// Fact it would commit none, and the checkpoint of its settlement would
/// authenticate nothing.
///
/// The witness of the next height does not open the source leaf here, so
/// the openings are the ones the node exports at the parent.
#[test]
fn resumed_range_without_history_keeps_parent_fact() -> Result<()> {
    let a = archive();
    let parent = LAST - 1;
    let (cursor, _) = a.replay_to(parent)?;
    assert!(
        cursor.pending().is_none(),
        "a source is pending at the parent"
    );
    let before = middle();
    let input = input(exported_resume(parent, &cursor)?, LAST..=LAST, before)?;
    assert!(input.heights.iter().all(|h| h.history.is_none()));

    let out = replay(&input)?;
    assert_eq!(out.facts, vec![metis_range::fact(cursor.published())]);
    assert_eq!(
        out.public_values.historyFactsDigest,
        metis_aggregation::history_facts_digest(&out.facts)
    );

    // The same range from the witness of the next height cannot start.
    let mut from_witness = input.clone();
    from_witness.start = a.start_after(parent, &cursor)?;
    assert_eq!(
        replay(&from_witness).unwrap_err().to_string(),
        "missing native witness path"
    );

    // A source the parent does not publish is rejected under the exported opening.
    let mut other = input;
    let Start::Parent(resume) = &mut other.start else {
        unreachable!()
    };
    resume.published.slot += 1;
    assert!(replay(&other).is_err());
    Ok(())
}

/// With the exported openings a replay resumes after every height of the
/// archive, and ends where the replay from Genesis does.
#[test]
fn resumes_after_every_height() -> Result<()> {
    let a = archive();
    let whole = &whole().public_values;
    for parent in 1..LAST {
        let (cursor, pending) = a.replay_to(parent)?;
        let mut input = input(
            exported_resume(parent, &cursor)?,
            parent + 1..=LAST,
            middle(),
        )?;
        if cursor.pending().is_some() && input.heights[0].history.is_none() {
            input.heights[0].history = pending;
        }
        let out = replay(&input)?;
        assert_eq!(out.public_values.post, whole.post, "resumed after {parent}");
    }

    Ok(())
}
