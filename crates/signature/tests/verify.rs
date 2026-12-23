//! The signature program on Metis's signed histories
//! `spec/testvectors/requests/TestMaximumRecoveryRecords.json.gz` (six
//! heights, whose journal is Metis's vector
//! `spec/testvectors/da/signature-public-values.json`),
//! `TestMaximumKeyRevealFeeWork.json.gz` (two heights, the second with
//! sixteen key reveals) and `TestInvalidKeyReveal.json.gz` (a height whose
//! candidate has a key reveal with an invalid proof of possession), all of
//! the Metis revision `Cargo.lock` pins.
use alloy_primitives::{B256, hex};
use metis_protocol::{
    Hash, HeaderRoot, ProtocolVersion, derive_block_id,
    key_reveal::KeyRevealSidecar,
    normal::ReplayRecord,
    signature_batch::{SignaturePublicValues, append_auth_height, initial_auth_list_commitment},
};
use metis_signature::{
    HeightInput, JOURNAL_BYTES, SIGNATURE_PROOF_VERSION, ScheduleWitness, SignatureInput, verify,
};
use serde_json::Value;
use ssz::{Decode, Encode};
use std::io::Read;
use tree_hash::TreeHash;

fn gz(bytes: &[u8]) -> Value {
    let mut json = String::new();
    flate2::read::GzDecoder::new(bytes)
        .read_to_string(&mut json)
        .unwrap();
    serde_json::from_str(&json).unwrap()
}

fn bytes(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().unwrap()).unwrap()
}

/// The signed records of a history.
fn records_of(archive: &[u8]) -> Vec<Vec<u8>> {
    gz(archive)["Steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| bytes(&step["Record"]))
        .collect()
}

/// The schedule the histories were made under: version 1 and no upgrade.
fn schedule() -> ScheduleWitness {
    ScheduleWitness {
        initial: 1,
        upgrades: vec![],
    }
}

/// The commitment `L1Settlement` holds for that schedule
/// (`spec/testvectors/da/settlement-config.json`).
fn schedule_commitment() -> B256 {
    let v: Value =
        serde_json::from_str(include_str!("../../da/tests/data/settlement-config.json")).unwrap();
    serde_json::from_value(v["prefixes"][0]["scheduleCommitment"].clone()).unwrap()
}

/// What the program commits for `journal`: it and the schedule commitment.
fn committed(journal: &[u8]) -> Vec<u8> {
    [journal, schedule_commitment().as_slice()].concat()
}

/// The signed records of the six-height history.
fn records() -> Vec<Vec<u8>> {
    records_of(include_bytes!(
        "../../da/tests/data/recovery-records.json.gz"
    ))
}

/// The two heights of the history with key reveals, as a Batch of its own.
fn key_reveal_input() -> SignatureInput {
    let heights: Vec<HeightInput> = records_of(include_bytes!(
        "../../da/tests/data/key-reveal-records.json.gz"
    ))
    .iter()
    .map(|record| HeightInput::from_signed_record(record).unwrap())
    .collect();
    SignatureInput {
        schedule: schedule(),
        journal: journal_of(&heights).encode().to_vec(),
        heights,
    }
}

/// Metis's journal for those heights.
fn journal() -> Vec<u8> {
    let v: Value = serde_json::from_str(include_str!(
        "../../da/tests/data/signature-public-values.json"
    ))
    .unwrap();
    bytes(&v["journal"])
}

fn input() -> SignatureInput {
    SignatureInput {
        schedule: schedule(),
        journal: journal(),
        heights: records()
            .iter()
            .map(|record| HeightInput::from_signed_record(record).unwrap())
            .collect(),
    }
}

/// The journal of `heights`, a sub-range of the history, as a Batch of its own.
fn journal_of(heights: &[HeightInput]) -> SignaturePublicValues {
    use metis_protocol::normal::ReplayInputs;
    let records: Vec<ReplayInputs> = heights
        .iter()
        .map(|h| ReplayInputs::from_ssz_bytes(&h.record).unwrap())
        .collect();
    let (first, last) = (&records[0], &records[records.len() - 1]);
    let network = B256::from(first.body.context.network_instance_id);
    let version = first.body.context.protocol_version;
    let parent = B256::from(first.header.parent_id);
    let (start, end) = (first.header.height, last.header.height);
    let mut auth = initial_auth_list_commitment(network, version, start, end, parent);
    for record in &records {
        auth =
            append_auth_height(auth, record.header.height, &record.auth_roots().unwrap()).unwrap();
    }

    SignaturePublicValues {
        network_instance_id: network,
        protocol_version: version,
        signature_proof_version: SIGNATURE_PROOF_VERSION,
        start_height: start,
        end_height: end,
        parent_block_id: parent,
        last_block_id: derive_block_id(HeaderRoot(Hash(last.header.tree_hash_root().0)))
            .0
            .0
            .into(),
        auth_list_commitment: auth,
    }
}

/// The program proves Metis's journal for the six heights: every signature
/// verifies, and the fold of the obligations is the vector's
/// `authListCommitment`.
#[test]
fn proves_metis_journal() {
    let input = input();
    assert_eq!(input.journal.len() + 32, JOURNAL_BYTES);
    let expected = SignaturePublicValues::decode(&input.journal).unwrap();
    assert_eq!(expected.protocol_version, ProtocolVersion(1));
    assert_eq!(expected.signature_proof_version, SIGNATURE_PROOF_VERSION);

    // The journal, then the commitment to the schedule it was checked under.
    assert_eq!(
        verify(&input).unwrap().as_slice(),
        committed(&input.journal)
    );

    // Every height has the Bid's and the result's signature.
    assert!(input.heights.iter().all(|h| h.signatures.len() == 2));

    // The journal recomputed from the records is the vector's, under this
    // program's profile.
    assert_eq!(journal_of(&input.heights), expected);
}

/// Heights with key reveals: every key-reveal proof verifies too.
#[test]
fn proves_key_reveals() {
    let input = key_reveal_input();
    assert!(input.heights.iter().any(|h| h.reveals.len() == 16));
    assert_eq!(
        verify(&input).unwrap().as_slice(),
        committed(&input.journal)
    );
}

/// A sub-range is a Batch of its own, with its own initial commitment.
#[test]
fn proves_sub_ranges() {
    let all = input().heights;
    for (from, to) in [(0, 1), (0, 3), (3, 6), (5, 6)] {
        let heights = all[from..to].to_vec();
        let journal = journal_of(&heights).encode().to_vec();
        let out = verify(&SignatureInput {
            schedule: schedule(),
            journal: journal.clone(),
            heights,
        })
        .unwrap();
        assert_eq!(out.as_slice(), committed(&journal));
    }
}

#[test]
fn rejects_wrong_witnesses() {
    let base = input();
    verify(&base).unwrap();
    let rejects = |what: &str, why: &str, change: &dyn Fn(&mut SignatureInput)| {
        let mut input = base.clone();
        change(&mut input);
        let error = format!("{:#}", verify(&input).expect_err(what));
        assert!(error.contains(why), "{what}: {error}");
    };

    // Signatures: each of them, at every height.
    for at in 0..base.heights.len() {
        for i in 0..base.heights[at].signatures.len() {
            rejects(
                "a changed signature",
                "invalid native signature",
                &|input| input.heights[at].signatures[i][7] ^= 1,
            );
        }
    }

    rejects(
        "the result's signature left out",
        "incomplete signature witness",
        &|input| {
            input.heights[0].signatures.remove(1);
        },
    );
    rejects(
        "one signature more",
        "incomplete signature witness",
        &|input| {
            let extra = input.heights[0].signatures[1].clone();
            input.heights[0].signatures.push(extra);
        },
    );
    rejects("no signature", "incomplete signature witness", &|input| {
        input.heights[0].signatures.clear()
    });
    rejects(
        "the Bid's and the result's signatures swapped",
        "invalid native signature",
        &|input| input.heights[0].signatures.swap(0, 1),
    );
    rejects(
        "the signatures of another height",
        "invalid native signature",
        &|input| input.heights[0].signatures = input.heights[4].signatures.clone(),
    );

    // Keys: the ones the obligations name.
    rejects(
        "the validator's key as the sequencer's",
        "signature witness KeyID mismatch",
        &|input| input.heights[0].bid_key = input.heights[0].validator_key.clone(),
    );
    rejects(
        "the sequencer's key as the validator's",
        "signature witness KeyID mismatch",
        &|input| input.heights[0].validator_key = input.heights[0].bid_key.clone(),
    );
    rejects(
        "a changed key",
        "signature witness KeyID mismatch",
        &|input| {
            let at = input.heights[0].validator_key.len() - 1;
            input.heights[0].validator_key[at] ^= 1;
        },
    );
    rejects("not a key", "signing key SSZ", &|input| {
        input.heights[0].bid_key.truncate(3)
    });

    // Key reveals: every sidecar, in order, in the history that has them.
    let reveals = key_reveal_input();
    verify(&reveals).unwrap();
    let revealing = reveals
        .heights
        .iter()
        .position(|h| !h.reveals.is_empty())
        .unwrap();
    let silent = reveals
        .heights
        .iter()
        .position(|h| h.reveals.is_empty())
        .unwrap();
    let rejects_reveals = |what: &str, why: &str, change: &dyn Fn(&mut SignatureInput)| {
        let mut input = reveals.clone();
        change(&mut input);
        let error = format!("{:#}", verify(&input).expect_err(what));
        assert!(error.contains(why), "{what}: {error}");
    };
    rejects_reveals(
        "a key-reveal sidecar left out",
        "incomplete key reveal witness",
        &|input| {
            input.heights[revealing].reveals.pop();
        },
    );
    rejects_reveals(
        "a sidecar for a height without reveals",
        "incomplete key reveal witness",
        &|input| {
            let extra = input.heights[revealing].reveals[0].clone();
            input.heights[silent].reveals.push(extra);
        },
    );
    rejects_reveals(
        "sidecars in another order",
        "key reveal preimage unavailable",
        &|input| input.heights[revealing].reveals.swap(0, 1),
    );
    rejects_reveals(
        "a sidecar with another proof",
        "key reveal preimage unavailable",
        &|input| {
            let reveal = &mut input.heights[revealing].reveals[0];
            let mut sidecar = KeyRevealSidecar::from_ssz_bytes(reveal).unwrap();
            sidecar.proof[0] ^= 1;
            *reveal = sidecar.as_ssz_bytes();
        },
    );

    // Records: the Batch's, all of them, in order.
    rejects(
        "a height left out",
        "record outside signature context",
        &|input| {
            input.heights.remove(2);
        },
    );
    rejects(
        "the last height left out",
        "signature range endpoint or commitment mismatch",
        &|input| {
            input.heights.pop();
        },
    );
    rejects(
        "a height twice",
        "record outside signature context",
        &|input| {
            let again = input.heights[5].clone();
            input.heights.push(again);
        },
    );
    rejects(
        "heights swapped",
        "record outside signature context",
        &|input| input.heights.swap(1, 2),
    );
    rejects("no height", "signature range endpoint", &|input| {
        input.heights.clear()
    });
    rejects("not a record", "record SSZ", &|input| {
        input.heights[0].record.truncate(100)
    });
    rejects(
        "a record whose body is not its header's",
        "record differs from committed body",
        &|input| {
            let mut signed = ReplayRecord::decode_canonical(&records()[0]).unwrap();
            signed.replay.body.context.open_time += 1;
            input.heights[0].record = signed.replay_inputs().as_ssz_bytes();
        },
    );
}

#[test]
fn rejects_another_journal() {
    let base = input();
    let expected = SignaturePublicValues::decode(&base.journal).unwrap();
    let rejects = |what: &str, why: &str, change: &dyn Fn(&mut SignaturePublicValues)| {
        let mut journal = expected;
        change(&mut journal);
        let error = verify(&SignatureInput {
            schedule: schedule(),
            journal: journal.encode().to_vec(),
            heights: base.heights.clone(),
        });
        let error = format!("{:#}", error.expect_err(what));
        assert!(error.contains(why), "{what}: {error}");
    };
    let other = B256::repeat_byte(1);
    let outside = "record outside signature context";
    let end = "signature range endpoint or commitment mismatch";
    rejects("another signature proof version", "", &|j| {
        j.signature_proof_version.0 += 1
    });
    rejects(
        "a protocol version the schedule does not end at",
        "",
        &|j| j.protocol_version = ProtocolVersion(2),
    );
    rejects("another network", outside, &|j| {
        j.network_instance_id = other
    });
    rejects("another parent", outside, &|j| j.parent_block_id = other);
    rejects("a later start", outside, &|j| j.start_height += 1);
    rejects("a later end", end, &|j| j.end_height += 1);
    rejects("an earlier end", outside, &|j| j.end_height -= 1);
    rejects("another last BlockID", end, &|j| j.last_block_id = other);
    rejects("another obligations commitment", end, &|j| {
        j.auth_list_commitment = other
    });
    rejects("a reversed range", "invalid signature context", &|j| {
        j.start_height = j.end_height + 1
    });
    rejects("a zero field", "invalid signature context", &|j| {
        j.auth_list_commitment = B256::ZERO
    });

    // Only 152 bytes are a journal.
    let mut longer = base.clone();
    longer.journal.push(0);
    assert!(verify(&longer).is_err());
    let mut shorter = base.clone();
    shorter.journal.pop();
    assert!(verify(&shorter).is_err());

    // The schedule is committed, and must end at the journal's version.
    let mut later = base.clone();
    later.schedule.upgrades.push((u64::MAX, 2));
    assert!(verify(&later).is_err());
    let mut second = base.clone();
    second.schedule.initial = 2;
    assert!(verify(&second).is_err());
}

/// A height whose candidate reveals sixteen keys, the last with an invalid
/// proof of possession: the sidecars prove the outcome the record claims,
/// the negative one included, and no other.
#[test]
fn negative_key_reveal_outcome() {
    let history = gz(include_bytes!("data/invalid-key-reveal.json.gz"));
    let step = &history["Steps"][2];
    let height = HeightInput::from_signed_record(&bytes(&step["Record"])).unwrap();
    assert_eq!(height.reveals.len(), 16);
    let journal = journal_of(std::slice::from_ref(&height));

    // The fold is over the roots Metis's Go node derived.
    let roots: Vec<[u8; 32]> = step["AuthStatementRoots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| bytes(v).try_into().unwrap())
        .collect();
    assert_eq!(roots.len(), 2 + 16);
    assert_eq!(
        journal.auth_list_commitment,
        append_auth_height(
            initial_auth_list_commitment(
                journal.network_instance_id,
                journal.protocol_version,
                journal.start_height,
                journal.end_height,
                journal.parent_block_id,
            ),
            journal.start_height,
            &roots,
        )
        .unwrap()
    );
    let run = |height: &HeightInput| {
        verify(&SignatureInput {
            schedule: schedule(),
            journal: journal.encode().to_vec(),
            heights: vec![height.clone()],
        })
    };
    assert_eq!(
        run(&height).unwrap().as_slice(),
        committed(&journal.encode())
    );

    // The failing proof replaced: the sidecar no longer opens the commitment.
    let mut unbound = height.clone();
    let mut sidecar = KeyRevealSidecar::from_ssz_bytes(&unbound.reveals[15]).unwrap();
    sidecar.proof[0] ^= 1;
    unbound.reveals[15] = sidecar.as_ssz_bytes();
    assert_eq!(
        run(&unbound).unwrap_err().to_string(),
        "key reveal preimage unavailable"
    );

    // A record that locates the fault at an earlier, valid reveal.
    let wrong = ReplayRecord::decode_canonical(&bytes(&step["WrongKeyRevealFault"])).unwrap();
    let mut claimed = HeightInput::from_signed_record(&wrong.as_ssz_bytes()).unwrap();
    claimed.reveals.truncate(15);
    assert_eq!(
        run(&claimed).unwrap_err().to_string(),
        "key reveal authentication outcome mismatch"
    );
}
