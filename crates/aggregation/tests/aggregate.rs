//! Aggregation checks on a two-Batch settlement whose first Batch is split
//! into two range proofs, and vectors shared with Metis and Solidity.
use alloy_primitives::{B256, U256, keccak256};
use alloy_sol_types::SolValue;
use metis_aggregation::{
    AggregationInput, Fact, HistoryWitness, OutboxCheckpoint, ProgramWords, RangePublicValues,
    Settlement, SettlementPublicValues, SignatureJournal, StateAnchor, aggregate,
    authenticate_history, batch_commitment, check_anchors, full_bitmap, history::checkpoint_id,
    history_facts_digest, range_publication_commitment, replay_commitment, vkey_commitment,
    witness::SyntheticL1,
};
use metis_da::DaPublicValues;
use metis_protocol::{
    ProtocolVersion, proof_artifact::initial_replay_commitment,
    signature_batch::initial_auth_list_commitment,
};
use std::sync::OnceLock;

/// Slot of the checkpoint the scenario's facts are authenticated under.
const CHECKPOINT: u64 = 8;

fn l1() -> &'static SyntheticL1 {
    static L1: OnceLock<SyntheticL1> = OnceLock::new();
    L1.get_or_init(|| SyntheticL1::new(12))
}

/// The Batches of the scenarios with more than one blob.
const BLOBS: [(u64, u64, u32); 3] = [(10, 19, 3), (20, 25, 1), (26, 30, 5)];

fn blobs(start: u64, end: u64) -> u32 {
    BLOBS
        .iter()
        .find(|(s, e, _)| (*s, *e) == (start, end))
        .map_or(1, |(_, _, blobs)| *blobs)
}

/// Execution time of height `h`.
fn time(h: u64) -> u64 {
    1000 + 2 * h
}

/// Protocol version of the scenario.
const VERSION: u32 = 3;

const DA_VKEY: [u32; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
const RANGE_VKEY: [u32; 8] = [9, 10, 11, 12, 13, 14, 15, 16];
const SIGNATURE_VKEY: [u32; 8] = [17, 18, 19, 20, 21, 22, 23, 24];

fn h(label: &str, i: u64) -> B256 {
    keccak256((label, i).abi_encode())
}

fn anchor(height: u64) -> StateAnchor {
    StateAnchor {
        consensusHeight: height,
        consensusBlockID: h("block", height),
        consensusStateRoot: h("cl", height),
        executionHeight: height,
        executionBlockHash: h("el", height),
        executionStateRoot: h("state", height),
        outbox: OutboxCheckpoint {
            present: true,
            identity: h("outbox", 0),
            root: h("outbox root", height),
            count: height,
        },
    }
}

fn da(start: u64, end: u64) -> DaPublicValues {
    DaPublicValues {
        network: h("network", 0),
        scheduleCommitment: h("schedule", 0),
        protocolVersion: VERSION,
        daCodecVersion: 1,
        batch: h("batch", start),
        startHeight: start,
        endHeight: end,
        startExecutionTime: time(start),
        endExecutionTime: time(end),
        parentBlockId: h("block", start - 1),
        lastBlockId: h("block", end),
        replay: h("replay", start),
        authListCommitment: h("auth", start),
        blobCount: blobs(start, end),
    }
}

/// The journal of the signature proof of `batch`.
fn signature(batch: &DaPublicValues) -> SignatureJournal {
    SignatureJournal {
        network: batch.network,
        protocol_version: batch.protocolVersion,
        signature_proof_version: 1,
        start_height: batch.startHeight,
        end_height: batch.endHeight,
        parent_block_id: batch.parentBlockId,
        last_block_id: batch.lastBlockId,
        auth_list_commitment: batch.authListCommitment,
        schedule_commitment: batch.scheduleCommitment,
    }
}

/// A range proof of `start..=end` inside `batch`, its accumulator running
/// from `before.0` to `after.0` and its obligations commitment from
/// `before.1` to `after.1`.
fn range(
    batch: &DaPublicValues,
    start: u64,
    end: u64,
    before: (B256, B256),
    after: (B256, B256),
) -> RangePublicValues {
    RangePublicValues {
        network: batch.network,
        scheduleCommitment: batch.scheduleCommitment,
        protocolVersion: batch.protocolVersion,
        batch: batch.batch,
        configHash: h("config", 0),
        startHeight: start,
        endHeight: end,
        accumulatorBefore: before.0,
        accumulatorAfter: after.0,
        authBefore: before.1,
        authAfter: after.1,
        historyFactsDigest: history_facts_digest(&facts(start)),
        gloasSlot: u64::MAX,
        parent: anchor(start - 1),
        post: anchor(end),
    }
}

fn facts(start: u64) -> Vec<Vec<u8>> {
    // Every range starts from the source of slot 2 and switches to one of its
    // own: slot 3, 4, 5 or 6. The lists are ascending.
    vec![l1().fact(2).encode(), l1().fact(start / 5 + 1).encode()]
}

/// The slots of the merged facts, ascending.
fn slots(facts: &[Vec<Vec<u8>>]) -> Vec<u64> {
    let mut slots: Vec<u64> = facts
        .iter()
        .flatten()
        .filter_map(|f| Fact::decode(f).ok())
        .map(|f| f.slot)
        .collect();
    slots.sort_unstable();
    slots.dedup();
    slots
}

/// The replay accumulator and the obligations commitment a Batch starts from.
fn a0(d: &DaPublicValues) -> (B256, B256) {
    (
        initial_replay_commitment(d.network, d.startHeight, d.endHeight, d.parentBlockId),
        initial_auth_list_commitment(
            d.network,
            ProtocolVersion(d.protocolVersion),
            d.startHeight,
            d.endHeight,
            d.parentBlockId,
        ),
    )
}

/// The replay accumulator and the obligations commitment a Batch ends at.
fn an(d: &DaPublicValues) -> (B256, B256) {
    (d.replay, d.authListCommitment)
}

/// Batches H10..=19 (ranges 10..=14, 15..=19) and H20..=25 (one range).
struct Scenario {
    das: Vec<DaPublicValues>,
    signatures: Vec<SignatureJournal>,
    ranges: Vec<RangePublicValues>,
    facts: Vec<Vec<Vec<u8>>>,
}

fn scenario() -> Scenario {
    let (b1, b2) = (da(10, 19), da(20, 25));
    let mid = (h("accumulator", 14), h("obligations", 14));
    let ranges = vec![
        range(&b1, 10, 14, a0(&b1), mid),
        range(&b1, 15, 19, mid, an(&b1)),
        range(&b2, 20, 25, a0(&b2), an(&b2)),
    ];
    Scenario {
        signatures: vec![signature(&b1), signature(&b2)],
        das: vec![b1, b2],
        ranges,
        facts: vec![facts(10), facts(15), facts(20)],
    }
}

impl Scenario {
    fn input(&self) -> AggregationInput {
        AggregationInput {
            da_vkey: DA_VKEY,
            signature_vkey: SIGNATURE_VKEY,
            range_vkey: RANGE_VKEY,
            da: self.das.iter().map(DaPublicValues::encode).collect(),
            signatures: self
                .signatures
                .iter()
                .map(SignatureJournal::encode)
                .collect(),
            ranges: self.ranges.iter().map(RangePublicValues::encode).collect(),
            facts: self.facts.clone(),
            history: l1().witness(CHECKPOINT, &slots(&self.facts)),
            instance: h("instance", 0).0,
            proof_config_hash: h("proof config", 0).0,
        }
    }

    fn run(&self) -> anyhow::Result<Settlement> {
        aggregate(&self.input(), |_, _| {})
    }

    fn rejects(&self, what: &str) {
        assert!(self.run().is_err(), "accepted: {what}");
    }
}

/// The registered ID of a witness's checkpoint.
fn id(history: &HistoryWitness) -> B256 {
    let c = &history.checkpoint;
    checkpoint_id(
        c.network.into(),
        c.instance.into(),
        c.epoch,
        c.header.slot,
        c.header.root(),
        c.header.state_root.into(),
        c.version,
    )
}

#[test]
fn aggregates_two_batches() {
    let s = scenario();
    let mut verified = Vec::new();
    let input = s.input();
    let out = aggregate(&input, |vkey, bytes| verified.push((*vkey, bytes.to_vec()))).unwrap();

    // Every sub-proof is verified under its program's key, with its exact
    // bytes: the DA proofs, then the signature proofs, then the range proofs.
    let expected: Vec<_> = input
        .da
        .iter()
        .map(|b| (DA_VKEY, b.clone()))
        .chain(input.signatures.iter().map(|b| (SIGNATURE_VKEY, b.clone())))
        .chain(input.ranges.iter().map(|b| (RANGE_VKEY, b.clone())))
        .collect();
    assert_eq!(expected.len(), 2 + 2 + 3);
    assert_eq!(verified, expected);

    let (b1, b2) = (&s.das[0], &s.das[1]);

    // The range of the claim, and every blob of both Batches published.
    let range = B256::from_slice(&[10, 25, time(10), time(25)].map(u64::to_be_bytes).concat());
    let bitmaps = [U256::from(0b111), U256::from(1)];
    assert_eq!(
        out,
        Settlement {
            values: SettlementPublicValues {
                network: b1.network,
                instance: h("instance", 0),
                proofConfigHash: h("proof config", 0),
                scheduleCommitment: h("schedule", 0),
                batchCommitment: batch_commitment(&[b1.batch, b2.batch]).unwrap(),
                replayCommitment: replay_commitment(&[b1.replay, b2.replay]).unwrap(),
                rangePublicationCommitment: range_publication_commitment(range, &bitmaps),
                historyCheckpointID: id(&input.history),
                parent: anchor(9),
                post: anchor(25),
            },
            programs: ProgramWords {
                rangeVkeyCommitment: vkey_commitment(&RANGE_VKEY),
                daVkeyCommitment: vkey_commitment(&DA_VKEY),
                signatureVkeyCommitment: vkey_commitment(&SIGNATURE_VKEY),
                configHash: h("config", 0),
            },
        }
    );

    // What the guest commits: the settlement's 28 words, then the four the
    // verifier adapter appends.
    let committed = out.encode();
    assert_eq!(committed.len(), 32 * 32);
    assert_eq!(committed[..28 * 32], out.values.abi_encode());
    assert_eq!(committed[28 * 32..], out.programs.abi_encode());
}

#[test]
fn one_batch_commits_as_a_list_of_one() {
    let mut s = scenario();
    s.das.truncate(1);
    s.signatures.truncate(1);
    s.ranges.truncate(2);
    s.facts.truncate(2);
    let out = s.run().unwrap().values;
    let b1 = &s.das[0];

    // The replay commitment is the Batch's own; the Batch commitment is of a
    // list of one, not the Batch's ID.
    assert_eq!(
        (out.batchCommitment, out.replayCommitment),
        (batch_commitment(&[b1.batch]).unwrap(), b1.replay)
    );
    assert_ne!(out.batchCommitment, b1.batch);
    assert_eq!(out.post, anchor(19));
}

/// A change that must make aggregation fail.
type Change = Box<dyn Fn(&mut Scenario)>;

#[test]
fn rejects_broken_links() {
    let base = scenario();
    let cases: Vec<(&str, Change)> = vec![
        (
            "no Batch",
            Box::new(|s| {
                s.das.clear();
                s.signatures.clear();
            }),
        ),
        (
            "a Batch without signature proof",
            Box::new(|s| {
                s.signatures.pop();
            }),
        ),
        (
            "a signature proof without Batch",
            Box::new(|s| s.signatures.push(s.signatures[1])),
        ),
        (
            "signature proofs in another order",
            Box::new(|s| s.signatures.swap(0, 1)),
        ),
        (
            "signature proof of another network",
            Box::new(|s| s.signatures[0].network = h("other", 0)),
        ),
        (
            "signature proof under another protocol version",
            Box::new(|s| s.signatures[1].protocol_version += 1),
        ),
        (
            "signature proof under another schedule",
            Box::new(|s| s.signatures[1].schedule_commitment = h("other", 0)),
        ),
        (
            "signature proof starting late",
            Box::new(|s| s.signatures[0].start_height += 1),
        ),
        (
            "signature proof ending early",
            Box::new(|s| s.signatures[0].end_height -= 1),
        ),
        (
            "signature proof from another parent",
            Box::new(|s| s.signatures[1].parent_block_id = h("other", 0)),
        ),
        (
            "signature proof to another last BlockID",
            Box::new(|s| s.signatures[1].last_block_id = h("other", 0)),
        ),
        (
            "signature proof of other obligations",
            Box::new(|s| s.signatures[0].auth_list_commitment = h("other", 0)),
        ),
        (
            // The DA and the range proofs agree on obligations nobody signed.
            "obligations the signature proof does not cover",
            Box::new(|s| {
                s.das[1].authListCommitment = h("other", 0);
                s.ranges[2].authAfter = h("other", 0);
            }),
        ),
        (
            "obligations start off the initial commitment",
            Box::new(|s| s.ranges[0].authBefore = h("other", 0)),
        ),
        (
            "obligations of the second Batch start at the first's end",
            Box::new(|s| s.ranges[2].authBefore = s.ranges[1].authAfter),
        ),
        (
            "obligations gap inside a Batch",
            Box::new(|s| s.ranges[1].authBefore = h("other", 0)),
        ),
        (
            "obligations end off the Batch's commitment",
            Box::new(|s| s.ranges[1].authAfter = h("other", 0)),
        ),
        (
            // The initial commitment names the protocol version.
            "range proofs started under another protocol version",
            Box::new(|s| {
                for d in &mut s.das {
                    d.protocolVersion += 1;
                }
                for j in &mut s.signatures {
                    j.protocol_version += 1;
                }

                for r in &mut s.ranges {
                    r.protocolVersion += 1;
                }
            }),
        ),
        (
            "another protocol version in a range",
            Box::new(|s| s.ranges[1].protocolVersion += 1),
        ),
        (
            "another schedule in a range",
            Box::new(|s| s.ranges[1].scheduleCommitment = h("other", 0)),
        ),
        (
            "no range proof",
            Box::new(|s| {
                s.ranges.clear();
                s.facts.clear();
            }),
        ),
        (
            "missing facts list",
            Box::new(|s| {
                s.facts.pop();
            }),
        ),
        ("Batch height gap", Box::new(|s| s.das[1].startHeight = 21)),
        (
            "Batch BlockID link",
            Box::new(|s| s.das[1].parentBlockId = h("other", 0)),
        ),
        (
            "another protocol version in a Batch",
            Box::new(|s| s.das[1].protocolVersion += 1),
        ),
        (
            "another schedule in a Batch",
            Box::new(|s| s.das[1].scheduleCommitment = h("other", 0)),
        ),
        (
            "a Batch earlier in time than the one before",
            Box::new(|s| s.das[1].startExecutionTime = s.das[0].endExecutionTime - 1),
        ),
        (
            "other network",
            Box::new(|s| s.das[1].network = h("other", 0)),
        ),
        (
            "other network in a range",
            Box::new(|s| s.ranges[2].network = h("other", 0)),
        ),
        (
            "other configuration",
            Box::new(|s| s.ranges[1].configHash = h("other", 0)),
        ),
        (
            "range starts after A0",
            Box::new(|s| s.ranges[0].accumulatorBefore = h("other", 0)),
        ),
        (
            "range starts late",
            Box::new(|s| {
                s.ranges[0].startHeight = 11;
                s.ranges[0].parent = anchor(10);
            }),
        ),
        (
            "range parent off the Batch parent",
            Box::new(|s| s.ranges[0].parent.consensusBlockID = h("other", 0)),
        ),
        (
            "accumulator gap inside a Batch",
            Box::new(|s| s.ranges[1].accumulatorBefore = h("other", 0)),
        ),
        (
            "range ends before the Batch",
            Box::new(|s| s.ranges[1].accumulatorAfter = h("other", 0)),
        ),
        (
            "last BlockID",
            Box::new(|s| {
                s.ranges[1].post.consensusBlockID = h("other", 0);
                s.ranges[2].parent.consensusBlockID = h("other", 0);
            }),
        ),
        (
            "last BlockID of the last Batch",
            Box::new(|s| s.ranges[2].post.consensusBlockID = h("other", 0)),
        ),
        (
            "state differs across the Batch boundary",
            Box::new(|s| s.ranges[2].parent.executionStateRoot = h("other", 0)),
        ),
        (
            "state differs inside a Batch",
            Box::new(|s| s.ranges[1].parent.outbox.count += 1),
        ),
        (
            "range of another Batch",
            Box::new(|s| s.ranges[1].batch = s.das[1].batch),
        ),
        (
            "Batch without range proofs",
            Box::new(|s| {
                s.ranges.truncate(2);
                s.facts.truncate(2);
            }),
        ),
        (
            "range proof beyond the last Batch",
            Box::new(|s| {
                // Continues the last state, so only the coverage check rejects it.
                let next = da(26, 30);
                s.ranges.push(range(&next, 26, 30, a0(&next), an(&next)));
                s.facts.push(facts(26));
            }),
        ),
        (
            "range heights against its anchors",
            Box::new(|s| s.ranges[2].post.consensusHeight = 24),
        ),
        ("facts digest", Box::new(|s| s.facts[0].push(vec![9]))),
        (
            "unsorted facts",
            Box::new(|s| {
                s.facts[0].reverse();
                s.ranges[0].historyFactsDigest = history_facts_digest(&s.facts[0]);
            }),
        ),
        (
            "Gloas slot differs",
            Box::new(|s| s.ranges[1].gloasSlot = u64::MAX - 1),
        ),
        (
            // The checkpoint's branch then has the wrong depth.
            "Gloas slot below a Fulu checkpoint",
            Box::new(|s| s.ranges.iter_mut().for_each(|r| r.gloasSlot = CHECKPOINT)),
        ),
        (
            "two facts of one slot",
            Box::new(|s| {
                let mut other = l1().fact(3);
                other.execution = l1().fact(4).execution;
                s.facts[1].insert(1, other.encode());
                s.ranges[1].historyFactsDigest = history_facts_digest(&s.facts[1]);
            }),
        ),
    ];
    for (what, change) in cases {
        let mut s = scenario();
        change(&mut s);
        s.rejects(what);
    }

    base.run().unwrap();

    // Noncanonical public values bytes.
    let mut input = base.input();
    input.ranges[0].push(0);
    assert!(aggregate(&input, |_, _| {}).is_err());
    let mut input = base.input();
    input.da[0].push(0);
    assert!(aggregate(&input, |_, _| {}).is_err());
    let mut input = base.input();
    input.signatures[0].push(0);
    assert!(aggregate(&input, |_, _| {}).is_err());
    let mut input = base.input();
    input.signatures[1].pop();
    assert!(aggregate(&input, |_, _| {}).is_err());

    // The configuration is the range proofs', as given: the verifier adapter
    // pins the one the settlement approved.
    let mut s = scenario();
    for r in &mut s.ranges {
        r.configHash = h("other", 0);
    }
    assert_eq!(s.run().unwrap().programs.configHash, h("other", 0));

    // The signature proof version is the signature program's to pin: its key
    // is committed, and the journals' value is not compared.
    let mut s = scenario();
    s.signatures[0].signature_proof_version = 2;
    s.run().unwrap();

    // Batches may share an execution time at their boundary.
    let mut s = scenario();
    s.das[1].startExecutionTime = s.das[0].endExecutionTime;
    s.run().unwrap();
}

/// The publication word of a Batch is all of its blobs: the settlement
/// commits the words it holds, so a Batch published in part does not settle.
#[test]
fn publication_is_of_every_blob() {
    assert_eq!(full_bitmap(1).unwrap(), U256::from(1));
    assert_eq!(full_bitmap(7).unwrap(), U256::from(0x7f));
    assert_eq!(full_bitmap(256).unwrap(), U256::MAX);
    assert!(full_bitmap(0).is_err());
    assert!(full_bitmap(257).is_err());

    let s = scenario();
    let out = s.run().unwrap().values;
    let range = B256::from_slice(&[10, 25, time(10), time(25)].map(u64::to_be_bytes).concat());
    let partial = [U256::from(0b101), U256::from(1)];
    assert_ne!(
        out.rangePublicationCommitment,
        range_publication_commitment(range, &partial)
    );

    // The blob count is the DA proof's.
    let mut more = scenario();
    more.das[1].blobCount = 2;
    assert_ne!(
        more.run().unwrap().values.rangePublicationCommitment,
        out.rangePublicationCommitment
    );
    let mut none = scenario();
    none.das[1].blobCount = 0;
    none.rejects("a Batch without blobs");
}

/// A change to a history witness.
type Tamper<'a> = &'a dyn Fn(&mut HistoryWitness);

/// The merged facts are authenticated under the witness's checkpoint, whose
/// ID is committed.
#[test]
fn history_is_authenticated() {
    let s = scenario();
    let run = |change: Tamper| {
        let mut input = s.input();
        change(&mut input.history);
        aggregate(&input, |_, _| {}).map(|out| (out.values.historyCheckpointID, id(&input.history)))
    };
    let (committed, expected) = run(&|_| {}).unwrap();
    assert_eq!(committed, expected);

    // The guest does not know which checkpoints are registered: a changed
    // preimage gives another ID, which `L1Settlement` finds unregistered.
    for change in [
        (&|w: &mut HistoryWitness| w.checkpoint.network[0] ^= 1) as Tamper,
        &|w| w.checkpoint.instance[0] ^= 1,
        &|w| w.checkpoint.version += 1,
        &|w| w.checkpoint.epoch += 1,
        &|w| w.checkpoint.header.slot += 1,
        &|w| w.checkpoint.header.state_root[0] ^= 1,
    ] {
        let (committed, expected) = run(change).unwrap();
        assert_eq!(committed, expected);
        assert_ne!(committed, run(&|_| {}).unwrap().0);
    }

    // The newest fact's own block as the checkpoint, and a much later one.
    let merged = slots(&s.facts);
    for checkpoint in [5, 11] {
        run(&|w| *w = l1().witness(checkpoint, &merged)).unwrap();
    }

    // A checkpoint older than a fact.
    assert!(run(&|w| *w = l1().witness(4, &merged)).is_err());

    let rejected: [(&str, Tamper); 9] = [
        ("checkpoint block body", &|w| {
            w.checkpoint.header.body_root[0] ^= 1
        }),
        ("checkpoint execution block", &|w| {
            w.checkpoint.execution[0] ^= 1
        }),
        ("execution branch", &|w| {
            w.checkpoint.execution_branch[3][0] ^= 1
        }),
        ("header bytes", &|w| w.headers[2][40] ^= 1),
        ("missing header", &|w| {
            w.headers.remove(1);
        }),
        ("headers below the oldest fact", &|w| {
            *w = l1().witness(CHECKPOINT, &[1, 2, 3, 4, 5]);
            w.beacons.remove(0);
        }),
        ("missing Beacon header", &|w| {
            w.beacons.pop();
        }),
        ("another Beacon header", &|w| w.beacons.swap(0, 1)),
        ("Beacon header of another slot", &|w| w.beacons[1].slot += 1),
    ];
    for (what, change) in rejected {
        assert!(run(change).is_err(), "accepted: {what}");
    }
}

#[test]
fn gloas_history() {
    const GLOAS: u64 = 6;
    let l1 = SyntheticL1::with_gloas(12, GLOAS);
    let run = |checkpoint: u64, facts: &[Fact], gloas: u64| {
        let slots: Vec<u64> = facts.iter().map(|f| f.slot).collect();
        let encoded: Vec<Vec<u8>> = facts.iter().map(Fact::encode).collect();
        let refs: Vec<&[u8]> = encoded.iter().map(Vec::as_slice).collect();
        authenticate_history(&l1.witness(checkpoint, &slots), &refs, gloas)
    };
    let facts: Vec<Fact> = [2, 4, 7, 9].map(|slot| l1.fact(slot)).to_vec();

    // A Gloas fact names the block below its slot's: the first Gloas block
    // and the last Fulu block share one.
    assert_eq!(l1.fact(GLOAS).execution, l1.fact(GLOAS - 1).execution);

    // Under a Gloas checkpoint, and the Fulu facts under a Fulu one.
    run(10, &facts, GLOAS).unwrap();
    run(9, &facts, GLOAS).unwrap();
    run(5, &facts[..2], GLOAS).unwrap();

    // The branch of a checkpoint is read at its fork's index.
    assert!(run(10, &facts, u64::MAX).is_err());
    assert!(run(5, &facts[..2], 5).is_err());

    let with = |at: usize, change: &dyn Fn(&mut Fact)| {
        let mut facts = facts.clone();
        change(&mut facts[at]);
        run(10, &facts, GLOAS)
    };

    // A Fulu fact is authenticated whole.
    assert!(with(1, &|f| f.beacon.0[0] ^= 1).is_err());
    assert!(with(1, &|f| f.execution.0[0] ^= 1).is_err());

    // A Gloas fact too: its Beacon block and slot along the Beacon headers
    // below the checkpoint, its execution block along the execution headers.
    assert!(with(2, &|f| f.execution.0[0] ^= 1).is_err());
    assert!(with(3, &|f| f.execution = l1.fact(3).execution).is_err());
    assert!(with(2, &|f| f.beacon.0[0] ^= 1).is_err());
    assert!(with(2, &|f| f.slot += 1).is_err());
    assert!(with(3, &|f| f.beacon = l1.fact(8).beacon).is_err());

    // A fact cannot change fork to get the other check.
    assert!(with(1, &|f| f.slot = GLOAS).is_err());
    assert!(with(2, &|f| f.slot = GLOAS - 1).is_err());

    // Which execution block a Gloas Beacon block builds on is not told here:
    // Gloas blocks can share one, and the range guest checks the pairing.
    with(3, &|f| f.execution = facts[2].execution).unwrap();

    // The Beacon headers run from the checkpoint block's parent down to the
    // oldest Gloas fact, here slots 9 to 7 under the checkpoint of slot 10.
    let slots = [2, 4, 7, 9];
    let encoded: Vec<Vec<u8>> = facts.iter().map(Fact::encode).collect();
    let refs: Vec<&[u8]> = encoded.iter().map(Vec::as_slice).collect();
    let full = l1.witness(10, &slots);
    assert_eq!(full.ancestors.len(), 3);
    type Tamper<'a> = &'a dyn Fn(&mut HistoryWitness);
    let cases: [(&str, Tamper); 5] = [
        ("no Beacon ancestors", &|w| w.ancestors.clear()),
        ("ancestors short of the oldest fact", &|w| {
            w.ancestors.pop();
        }),
        ("ancestors past the oldest fact", &|w| {
            w.ancestors = l1.witness(10, &[6]).ancestors
        }),
        ("ancestors out of order", &|w| w.ancestors.swap(0, 1)),
        ("changed ancestor", &|w| w.ancestors[2].slot += 1),
    ];
    for (what, tamper) in cases {
        let mut w = full.clone();
        tamper(&mut w);
        assert!(
            authenticate_history(&w, &refs, GLOAS).is_err(),
            "accepted: {what}"
        );
    }

    // A fact of the checkpoint block itself needs none.
    assert!(l1.witness(9, &[9]).ancestors.is_empty());
    run(9, &[l1.fact(9)], GLOAS).unwrap();

    // The last payload before Gloas is the checkpoint L1 block of the first
    // Gloas checkpoint:
    // that block's parent is the Beacon block carrying it.
    let last = [l1.fact(GLOAS - 1)];
    run(GLOAS, &last, GLOAS).unwrap();
    run(GLOAS + 1, &last, GLOAS).unwrap();

    // Not another Fulu block for that payload, as an older fact would be.
    let mut other = l1.fact(GLOAS - 2);
    other.execution = last[0].execution;
    assert!(run(GLOAS, &[other], GLOAS).is_err());
}

/// Gloas slots that withhold their payload have a Beacon block and no
/// execution block.
#[test]
fn withheld_payloads() {
    const GLOAS: u64 = 6;
    let run = |l1: &SyntheticL1, checkpoint: u64, slots: &[u64]| {
        let encoded: Vec<Vec<u8>> = slots.iter().map(|s| l1.fact(*s).encode()).collect();
        let refs: Vec<&[u8]> = encoded.iter().map(Vec::as_slice).collect();
        authenticate_history(&l1.witness(checkpoint, slots), &refs, GLOAS)
    };

    // Slots 8 and 9 withhold: the blocks of 8, 9 and 10 all build on the
    // payload of slot 7, and so do their sources.
    let l1 = SyntheticL1::with_withheld(14, GLOAS, &[8, 9]);
    assert_eq!(l1.fact(8).execution, l1.fact(10).execution);
    assert_ne!(l1.fact(8).execution, l1.fact(11).execution);
    run(&l1, 13, &[2, 4, 8, 9, 10, 12]).unwrap();

    // A checkpoint whose own payload is withheld, or that builds on a
    // withheld slot.
    run(&l1, 9, &[2, 4, 8]).unwrap();
    run(&l1, 10, &[2, 4, 8, 9]).unwrap();

    // The witness holds one header per payload, not per slot: those of
    // slots 12, 11, 10 and 7.
    assert_eq!(l1.witness(13, &[8]).headers.len(), 4);

    // The first Gloas slots withhold: the first payload after the fork names
    // the Beacon block before its own, not the last Fulu block. The Beacon
    // headers of slots 7 and 6 link it down to that block.
    let l1 = SyntheticL1::with_withheld(14, GLOAS, &[GLOAS, GLOAS + 1]);
    run(&l1, 13, &[2, 4, GLOAS, 9]).unwrap();
    let last = [GLOAS - 1];
    let facts = [l1.fact(GLOAS - 1).encode()];
    let refs = [facts[0].as_slice()];
    let full = l1.witness(13, &last);
    assert_eq!(full.bridge.len(), 2);
    authenticate_history(&full, &refs, GLOAS).unwrap();

    // Under a checkpoint below the first payload after the fork, the bridge
    // starts at the checkpoint block's parent.
    assert_eq!(l1.witness(GLOAS + 1, &last).bridge.len(), 1);
    run(&l1, GLOAS + 1, &last).unwrap();
    run(&l1, GLOAS + 2, &last).unwrap();

    type Tamper<'a> = &'a dyn Fn(&mut HistoryWitness);
    let cases: [(&str, Tamper); 5] = [
        ("no bridge", &|w| w.bridge.clear()),
        ("short bridge", &|w| {
            w.bridge.pop();
        }),
        ("bridge out of order", &|w| w.bridge.swap(0, 1)),
        ("changed bridge header", &|w| {
            w.bridge[1].proposer_index += 1
        }),
        ("bridge past the fact", &|w| {
            let below = w.beacons[0].clone();
            w.bridge.push(below)
        }),
    ];
    for (what, tamper) in cases {
        let mut w = full.clone();
        tamper(&mut w);
        assert!(
            authenticate_history(&w, &refs, GLOAS).is_err(),
            "accepted: {what}"
        );
    }

    // The bridge cannot give that payload to an older Fulu block: it is not
    // the block the payload names as its parent's child.
    let mut older = l1.fact(GLOAS - 2);
    older.execution = l1.fact(GLOAS - 1).execution;
    let mut w = full.clone();
    w.bridge.push(w.beacons[0].clone());
    w.beacons = l1.witness(13, &[GLOAS - 2]).beacons;
    let encoded = older.encode();
    assert!(authenticate_history(&w, &[encoded.as_slice()], GLOAS).is_err());
}

/// Metis's vector of a registered checkpoint
/// (`spec/testvectors/da/history-checkpoint.json`).
#[test]
fn checkpoint_id_vector() {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("data/history-checkpoint.json")).unwrap();
    assert_eq!(vector_checkpoint_id(&v), word(&v["CheckpointID"]));
}

fn word(v: &serde_json::Value) -> B256 {
    v.as_str().unwrap().parse().unwrap()
}

fn vector_checkpoint_id(v: &serde_json::Value) -> B256 {
    checkpoint_id(
        word(&v["Network"]),
        word(&v["Instance"]),
        v["Epoch"].as_u64().unwrap(),
        v["Slot"].as_u64().unwrap(),
        word(&v["BlockRoot"]),
        word(&v["StateRoot"]),
        v["HistoryVersion"].as_u64().unwrap() as u32,
    )
}

/// The anchor checks of `L1Settlement.acceptRange` hold for the settled
/// transition, here from H9 to H25.
#[test]
fn settled_transition_checks() {
    let (parent, post) = (anchor(9), anchor(25));
    check_anchors(&parent, &post).unwrap();
    let absent = OutboxCheckpoint {
        present: false,
        identity: B256::ZERO,
        root: B256::ZERO,
        count: 0,
    };
    type Edit = Box<dyn Fn(&mut StateAnchor, &mut StateAnchor)>;
    let rejected: Vec<(&str, Edit)> = vec![
        (
            "consensus height does not advance",
            Box::new(|parent, post| post.consensusHeight = parent.consensusHeight),
        ),
        (
            "execution height goes back or outruns the consensus height",
            Box::new(|parent, post| post.executionHeight = parent.executionHeight - 1),
        ),
        (
            "execution height goes back or outruns the consensus height",
            Box::new(|parent, post| post.executionHeight = parent.executionHeight + 17),
        ),
        (
            "execution state changes at an unchanged execution height",
            Box::new(|parent, post| {
                post.executionHeight = parent.executionHeight;
                post.executionBlockHash = parent.executionBlockHash;
                post.outbox = parent.outbox.clone();
            }),
        ),
        (
            "execution state changes at an unchanged execution height",
            Box::new(|parent, post| {
                post.executionHeight = parent.executionHeight;
                post.executionBlockHash = parent.executionBlockHash;
                post.executionStateRoot = parent.executionStateRoot;
            }),
        ),
        (
            "absent Outbox is not zero",
            Box::new(|parent, post| {
                parent.outbox.present = false;
                post.outbox.present = false;
            }),
        ),
        (
            "Outbox disappears or changes its domain",
            Box::new(move |_, post| post.outbox = absent.clone()),
        ),
        (
            "Outbox disappears or changes its domain",
            Box::new(|_, post| post.outbox.identity = h("other outbox", 0)),
        ),
        (
            "Outbox loses messages",
            Box::new(|parent, post| post.outbox.count = parent.outbox.count - 1),
        ),
        (
            "Outbox root changes without a message",
            Box::new(|parent, post| post.outbox.count = parent.outbox.count),
        ),
    ];
    for (error, edit) in rejected {
        let (mut parent, mut post) = (parent.clone(), post.clone());
        edit(&mut parent, &mut post);
        assert_eq!(
            check_anchors(&parent, &post).unwrap_err().to_string(),
            error
        );
    }

    type Keep = Box<dyn Fn(&mut StateAnchor, &mut StateAnchor)>;
    let accepted: Vec<(&str, Keep)> = vec![
        (
            "no execution block",
            Box::new(|parent, post| {
                post.executionHeight = parent.executionHeight;
                post.executionBlockHash = parent.executionBlockHash;
                post.executionStateRoot = parent.executionStateRoot;
                post.outbox = parent.outbox.clone();
            }),
        ),
        (
            "Outbox appears",
            Box::new(|parent, _| {
                parent.outbox = OutboxCheckpoint {
                    present: false,
                    identity: B256::ZERO,
                    root: B256::ZERO,
                    count: 0,
                }
            }),
        ),
    ];
    for (what, edit) in accepted {
        let (mut parent, mut post) = (parent.clone(), post.clone());
        edit(&mut parent, &mut post);
        check_anchors(&parent, &post).unwrap_or_else(|e| panic!("{what}: {e}"));
    }

    // The aggregation applies them to the first parent and the last post.
    let mut s = scenario();
    s.ranges[2].post.outbox.count = 1;
    assert_eq!(s.run().unwrap_err().to_string(), "Outbox loses messages");
    let mut s = scenario();
    s.ranges[2].post.executionHeight = 100;
    assert_eq!(
        s.run().unwrap_err().to_string(),
        "execution height goes back or outruns the consensus height"
    );
}

#[test]
#[should_panic(expected = "rejected proof")]
fn a_failed_sub_proof_aborts() {
    let s = scenario();
    let bad = s.input().ranges[1].clone();
    let _ = aggregate(&s.input(), |_, bytes| {
        if bytes == bad.as_slice() {
            panic!("rejected proof");
        }
    });
}

/// The public values `L1Settlement` verified a proof over on a devnet
/// (`spec/testvectors/da/accepted-range.json`) are the struct's encoding,
/// and their commitments are the ones computed here.
#[test]
fn settlement_public_values_are_metis() {
    use alloy_primitives::hex;
    let v: serde_json::Value =
        serde_json::from_str(include_str!("data/accepted-range.json")).unwrap();
    let raw = hex::decode(v["publicValues"].as_str().unwrap()).unwrap();
    assert_eq!(raw.len(), 28 * 32);
    let values = SettlementPublicValues::abi_decode(&raw).unwrap();
    assert_eq!(values.encode(), raw);
    assert_eq!(values.batchCommitment, word(&v["batchCommitment"]));
    assert_eq!(
        values.batchCommitment,
        batch_commitment(&[word(&v["batchID"])]).unwrap()
    );
    assert_eq!(values.replayCommitment, word(&v["replayCommitment"]));
    assert_eq!(
        values.rangePublicationCommitment,
        word(&v["rangePublicationCommitment"])
    );

    // One Batch of one blob, published.
    assert_eq!(v["blobVersionedHashes"].as_array().unwrap().len(), 1);
    assert_eq!(
        values.rangePublicationCommitment,
        range_publication_commitment(word(&v["range"]), &[full_bitmap(1).unwrap()])
    );
    assert_eq!(
        values.historyCheckpointID,
        vector_checkpoint_id(&v["historyCheckpoint"])
    );

    // The range is of the heights the anchors span.
    let range = word(&v["range"]);
    let part = |i: usize| u64::from_be_bytes(range[8 * i..8 * i + 8].try_into().unwrap());
    assert_eq!(part(0), values.parent.consensusHeight + 1);
    assert_eq!(part(1), values.post.consensusHeight);
    check_anchors(&values.parent, &values.post).unwrap();
}

/// Metis's vectors of the three commitments of a claim
/// (`spec/testvectors/da/settlement-ranges.json`).
#[test]
fn settlement_range_vectors() {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("data/settlement-ranges.json")).unwrap();
    let vectors = all["vectors"].as_array().unwrap();
    assert!(
        vectors
            .iter()
            .any(|v| v["batches"].as_array().unwrap().len() > 1)
    );

    for v in vectors {
        let list =
            |name: &str| -> Vec<B256> { v[name].as_array().unwrap().iter().map(word).collect() };
        let bitmaps: Vec<U256> = list("bitmaps").into_iter().map(Into::into).collect();
        assert_eq!(
            batch_commitment(&list("batches")).unwrap(),
            word(&v["batchCommitment"])
        );
        assert_eq!(
            replay_commitment(&list("replays")).unwrap(),
            word(&v["replayCommitment"])
        );
        assert_eq!(
            range_publication_commitment(word(&v["range"]), &bitmaps),
            word(&v["rangePublicationCommitment"])
        );
    }

    // No Batch, more than one settlement takes, or a Batch twice.
    let a = keccak256(b"a");
    assert!(batch_commitment(&[]).is_err());
    assert!(batch_commitment(&[a, a]).is_err());
    assert!(batch_commitment(&vec![a; 65]).is_err());
}

/// `SignatureJournal` is Metis `SignaturePublicValues` followed by the
/// schedule commitment: the journal vector decodes to the same fields and
/// encodes back to the same bytes.
#[test]
fn signature_journal_is_metis() {
    use alloy_primitives::hex;
    use metis_protocol::signature_batch::SignaturePublicValues;
    let v: serde_json::Value = serde_json::from_str(include_str!(
        "../../da/tests/data/signature-public-values.json"
    ))
    .unwrap();
    let journal = hex::decode(v["journal"].as_str().unwrap()).unwrap();
    assert_eq!(journal.len(), 152);
    let schedule = h("schedule", 0);
    let raw = [journal.as_slice(), schedule.as_slice()].concat();
    let ours = SignatureJournal::decode(&raw).unwrap();
    let metis = SignaturePublicValues::decode(&journal).unwrap();
    assert_eq!(
        ours,
        SignatureJournal {
            network: metis.network_instance_id,
            protocol_version: metis.protocol_version.0,
            signature_proof_version: metis.signature_proof_version.0,
            start_height: metis.start_height,
            end_height: metis.end_height,
            parent_block_id: metis.parent_block_id,
            last_block_id: metis.last_block_id,
            auth_list_commitment: metis.auth_list_commitment,
            schedule_commitment: schedule,
        }
    );
    assert_eq!((ours.start_height, ours.end_height), (1, 6));
    assert_eq!(ours.encode(), raw);
    assert_eq!(ours.encode()[..152], metis.encode());

    // Only the exact length is a journal.
    assert!(SignatureJournal::decode(&raw[..183]).is_err());
    assert!(SignatureJournal::decode(&journal).is_err());
    let mut longer = raw.clone();
    longer.push(0);
    assert!(SignatureJournal::decode(&longer).is_err());
    assert!(SignatureJournal::decode(&[]).is_err());

    // Every byte is a field's: no two journals decode alike.
    for at in 0..raw.len() {
        let mut changed = raw.clone();
        changed[at] ^= 1;
        assert_ne!(
            SignatureJournal::decode(&changed).unwrap(),
            ours,
            "byte {at}"
        );
    }
}

/// The word decoders equal alloy's `abi_decode` and reject what it would not
/// produce: other lengths, nonzero integer padding, bools other than 0 and 1.
#[test]
fn word_decoders_are_strict_abi() {
    use alloy_sol_types::SolType;
    use metis_aggregation::{decode_da, decode_range};
    let s = scenario();
    for da in &s.das {
        let bytes = da.encode();
        assert_eq!(&decode_da(&bytes).unwrap(), da);
        assert_eq!(
            &<DaPublicValues as SolType>::abi_decode(&bytes).unwrap(),
            da
        );
    }

    for range in &s.ranges {
        let bytes = range.encode();
        assert_eq!(&decode_range(&bytes).unwrap(), range);
        assert_eq!(
            &<RangePublicValues as SolType>::abi_decode(&bytes).unwrap(),
            range
        );
    }

    let da = s.das[0].encode();
    let range = s.ranges[0].encode();
    let mut longer = da.clone();
    longer.extend([0; 32]);
    assert!(decode_da(&longer).is_err());
    assert!(decode_da(&da[..da.len() - 1]).is_err());
    assert!(decode_range(&da).is_err());
    assert_eq!(da.len(), 14 * 32);
    assert_eq!(range.len(), 33 * 32);

    // protocolVersion is word 2, daCodecVersion word 3 and blobCount word 13
    // (uint32); their padding must be zero.
    for word in [2, 3, 13] {
        let mut padded = da.clone();
        padded[word * 32] = 1;
        assert!(decode_da(&padded).is_err());
        let mut padded = da.clone();
        padded[word * 32 + 27] = 1;
        assert!(decode_da(&padded).is_err());
    }

    // startExecutionTime is word 7 (uint64).
    let mut padded = da.clone();
    padded[7 * 32 + 23] = 1;
    assert!(decode_da(&padded).is_err());

    // protocolVersion is word 2 (uint32) and startHeight word 5 (uint64).
    let mut padded = range.clone();
    padded[2 * 32 + 27] = 1;
    assert!(decode_range(&padded).is_err());
    let mut padded = range.clone();
    padded[5 * 32 + 23] = 1;
    assert!(decode_range(&padded).is_err());

    // gloasSlot is word 12 (uint64).
    let mut padded = range.clone();
    padded[12 * 32] = 1;
    assert!(decode_range(&padded).is_err());

    // parent.outbox.present is word 19 (bool).
    let mut flag = range.clone();
    flag[19 * 32 + 31] = 2;
    assert!(decode_range(&flag).is_err());
    flag[19 * 32 + 31] = 0;
    assert!(!decode_range(&flag).unwrap().parent.outbox.present);
}
