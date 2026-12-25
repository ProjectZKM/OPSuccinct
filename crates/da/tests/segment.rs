//! Metis test vectors `spec/testvectors/da/segment` (one record in one Zstd
//! segment in one blob) and `spec/testvectors/da/pair` (two records over two
//! blobs), both of the Metis revision `Cargo.lock` pins. KZG commitments and
//! proofs come from `c-kzg`.
use alloy_primitives::B256;
use metis_da::{
    DaInput, DaPublicValues, Manifest, ScheduleWitness, blob_hashes, kzg_witness, verify,
};

struct Vector {
    manifest: Manifest,
    hashes: Vec<B256>,
    batch: B256,
}

fn vector() -> Vector {
    let v: serde_json::Value = serde_json::from_str(include_str!("data/manifest.json")).unwrap();
    Vector {
        manifest: serde_json::from_value(v["Manifest"].clone()).unwrap(),
        hashes: serde_json::from_value(v["BlobVersionedHashes"].clone()).unwrap(),
        batch: v["Batch"].as_str().unwrap().parse().unwrap(),
    }
}

/// The schedule the vectors were made under: version 1 and no upgrade.
fn schedule() -> ScheduleWitness {
    ScheduleWitness {
        initial: 1,
        upgrades: vec![],
    }
}

/// The commitment `L1Settlement` holds for that schedule
/// (`spec/testvectors/da/settlement-config.json`).
fn schedule_commitment() -> B256 {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("data/settlement-config.json")).unwrap();
    serde_json::from_value(v["prefixes"][0]["scheduleCommitment"].clone()).unwrap()
}

fn input_of(manifest: &Manifest, blobs: &[u8]) -> DaInput {
    let manifest = manifest.abi_encode();
    let blobs = blobs.to_vec();
    let kzg = kzg_witness(&manifest, &blobs).unwrap();
    DaInput {
        schedule: schedule(),
        blob_hashes: blob_hashes(&kzg),
        kzg,
        manifest,
        blobs,
    }
}

fn input(v: &Vector) -> DaInput {
    let input = input_of(&v.manifest, include_bytes!("data/blob.bin"));

    // The hashes of the commitments are the vector's.
    assert_eq!(input.blob_hashes, v.hashes.concat());
    input
}

#[test]
fn public_values_match_metis_vector() {
    let v = vector();
    let public = verify(&input(&v)).unwrap();
    let m = &v.manifest;
    assert_eq!(m.id(), v.batch);
    assert_eq!(
        public,
        DaPublicValues {
            network: m.network_instance_id,
            scheduleCommitment: schedule_commitment(),
            protocolVersion: 1,
            daCodecVersion: 1,
            batch: v.batch,
            startHeight: m.start_height,
            endHeight: m.end_height,
            startExecutionTime: m.start_execution_time,
            endExecutionTime: m.end_execution_time,
            parentBlockId: m.parent_block_id,
            lastBlockId: m.last_block_id,
            replay: m.replay_commitment,
            authListCommitment: m.auth_list_commitment,
            blobCount: 1,
        }
    );

    // Fourteen static words.
    assert_eq!(public.encode().len(), 14 * 32);
    assert_eq!(DaPublicValues::decode(&public.encode()).unwrap(), public);
    let mut padded = public.encode();
    padded.push(0);
    assert!(DaPublicValues::decode(&padded).is_err());
}

/// The records are read under the rules of the schedule's last version, and
/// a Batch whose execution times it gives another version is not of it.
#[test]
fn rejects_another_schedule() {
    let v = vector();
    let time = v.manifest.start_execution_time;
    let with = |schedule: ScheduleWitness| {
        verify(&DaInput {
            schedule,
            ..input(&v)
        })
    };

    // An upgrade after the Batch: the schedule commits another prefix, and
    // its last version is not the Batch's.
    assert!(
        with(ScheduleWitness {
            initial: 1,
            upgrades: vec![(time + 1, 2)],
        })
        .is_err()
    );

    // The records are of version 1.
    assert!(
        with(ScheduleWitness {
            initial: 2,
            upgrades: vec![],
        })
        .is_err()
    );
    assert!(
        with(ScheduleWitness {
            initial: 1,
            upgrades: vec![(time, 2)],
        })
        .is_err()
    );

    // Not a schedule: versions must be consecutive and times increasing.
    assert!(
        with(ScheduleWitness {
            initial: 1,
            upgrades: vec![(time + 1, 3)],
        })
        .is_err()
    );
}

#[test]
fn rejects_altered_blob() {
    let v = vector();

    // A payload byte of the record stream.
    let mut changed = input(&v);
    changed.blobs[40] ^= 1;
    assert!(verify(&changed).is_err());

    // A nonzero high byte of a field element.
    let mut changed = input(&v);
    changed.blobs[32] = 0x40;
    assert!(verify(&changed).is_err());

    // Nonzero padding after the encoded length.
    let mut changed = input(&v);
    *changed.blobs.last_mut().unwrap() = 1;
    assert!(verify(&changed).is_err());

    // A truncated blob.
    let mut changed = input(&v);
    changed.blobs.pop();
    assert!(verify(&changed).is_err());
}

#[test]
fn rejects_altered_manifest() {
    let v = vector();
    let with = |f: &dyn Fn(&mut Manifest)| {
        let mut m = v.manifest.clone();
        f(&mut m);
        DaInput {
            manifest: m.abi_encode(),
            ..input(&v)
        }
    };

    for (what, changed) in [
        (
            "replay",
            with(&|m| m.replay_commitment = B256::repeat_byte(1)),
        ),
        (
            "last block",
            with(&|m| m.last_block_id = B256::repeat_byte(1)),
        ),
        (
            "parent",
            with(&|m| m.parent_block_id = B256::repeat_byte(1)),
        ),
        ("end height", with(&|m| m.end_height += 1)),
        ("start time", with(&|m| m.start_execution_time -= 1)),
        ("end time", with(&|m| m.end_execution_time += 1)),
        ("length", with(&|m| m.encoded_length += 1)),
        (
            "obligations",
            with(&|m| m.auth_list_commitment = B256::repeat_byte(1)),
        ),
        (
            "blob root",
            with(&|m| m.blob_hashes_root = B256::repeat_byte(1)),
        ),
        (
            "network",
            with(&|m| m.network_instance_id = B256::repeat_byte(1)),
        ),
        // A second blob position: the root and the blob count no longer match.
        (
            "second blob",
            with(&|m| m.encoded_length += metis_da::BLOB_CAPACITY as u64),
        ),
        ("no length", with(&|m| m.encoded_length = 0)),
    ] {
        assert!(verify(&changed).is_err(), "{what}");
    }

    // The BatchID is part of every blob's challenge: the Manifest of another
    // Batch over the same blob needs other proofs.
    let mut padded = input(&v);
    padded.manifest.push(0);
    assert!(verify(&padded).is_err());
    let mut noncanonical = input(&v);
    noncanonical.manifest[32] = 1;
    assert!(verify(&noncanonical).is_err());
}

/// The ordered versioned hashes must be the ones the Manifest's root commits
/// to, one per blob.
#[test]
fn rejects_other_blob_hashes() {
    let v = vector();
    let with = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut changed = input(&v);
        f(&mut changed.blob_hashes);
        verify(&changed)
    };
    with(&|_| {}).unwrap();
    assert!(with(&|h| h[5] ^= 1).is_err());
    assert!(with(&|h| h[0] = 2).is_err());
    assert!(with(&|h| h.clear()).is_err());
    assert!(with(&|h| h.extend_from_within(..)).is_err());
    assert!(
        with(&|h| {
            h.pop();
        })
        .is_err()
    );

    // A root over another hash, with the blob of the vector: the commitment
    // is not that hash's.
    let other = B256::repeat_byte(1);
    let mut manifest = v.manifest.clone();
    manifest.blob_hashes_root = metis_da_blob::manifest::blob_hash_root(&[other]);
    let changed = DaInput {
        manifest: manifest.abi_encode(),
        blob_hashes: other.to_vec(),
        ..input(&v)
    };
    assert!(verify(&changed).is_err());
}

/// The two-blob vector: the stream fills the first blob and part of the
/// second, and the Manifest's root is over both hashes in order.
#[test]
fn two_blob_batch() {
    let manifest: Manifest = serde_json::from_str(include_str!("data/pair/manifest.json")).unwrap();

    // network, settlement, BatchID, the two versioned hashes.
    let context = include_bytes!("data/pair/public.bin");
    let word = |i: usize| B256::from_slice(&context[32 * i..32 * (i + 1)]);
    assert_eq!(manifest.id(), word(2));
    let input = input_of(&manifest, include_bytes!("data/pair/blob.bin"));
    assert_eq!(input.blob_hashes, context[96..160]);
    let public = verify(&input).unwrap();
    assert_eq!(public.blobCount, 2);
    assert_eq!((public.startHeight, public.endHeight), (1, 2));
    assert_eq!(public.batch, word(2));
    assert_eq!(public.authListCommitment, manifest.auth_list_commitment);
    assert_eq!(public.scheduleCommitment, schedule_commitment());

    // The hashes, the blobs and the openings are bound to their positions.
    let swap = |bytes: &mut Vec<u8>| {
        let half = bytes.len() / 2;
        bytes.rotate_left(half);
    };
    let mut changed = input.clone();
    swap(&mut changed.blob_hashes);
    assert!(verify(&changed).is_err());
    let mut changed = input.clone();
    swap(&mut changed.blob_hashes);
    swap(&mut changed.blobs);
    swap(&mut changed.kzg);
    assert!(verify(&changed).is_err());

    // One blob of the two.
    let mut changed = input.clone();
    changed.blob_hashes.truncate(32);
    changed.blobs.truncate(131072);
    changed.kzg.truncate(96);
    assert!(verify(&changed).is_err());

    // The host side rejects blobs that are not the Manifest's.
    let mut other = input.blobs.clone();
    swap(&mut other);
    assert!(kzg_witness(&input.manifest, &other).is_err());
}

#[test]
fn rejects_wrong_kzg() {
    let v = vector();

    // A commitment byte: no longer the versioned hash's commitment.
    let mut changed = input(&v);
    changed.kzg[5] ^= 1;
    assert!(verify(&changed).is_err());

    // A proof byte: not a point, or a proof of another value.
    let mut changed = input(&v);
    changed.kzg[60] ^= 1;
    assert!(verify(&changed).is_err());

    // The commitment as its own proof.
    let mut changed = input(&v);
    let commitment = changed.kzg[..48].to_vec();
    changed.kzg[48..].copy_from_slice(&commitment);
    assert!(verify(&changed).is_err());

    // Missing or extra bytes.
    let mut changed = input(&v);
    changed.kzg.pop();
    assert!(verify(&changed).is_err());
    let mut changed = input(&v);
    changed.kzg.extend_from_slice(&[0; 96]);
    assert!(verify(&changed).is_err());
}

/// The challenge of a blob depends on the Batch, the position, the versioned
/// hash and every byte of the blob.
#[test]
fn opening_binds_its_transcript() {
    let v = vector();
    let blob: &[u8; 131072] = include_bytes!("data/blob.bin");
    let domain = metis_da::fr::Domain::new();
    let open = |batch: B256, index: u32, blob: &[u8; 131072], hash: B256| {
        metis_da::open(batch, index, blob, hash, &domain)
    };
    let base = open(v.batch, 0, blob, v.hashes[0]);
    assert_eq!(base, open(v.batch, 0, blob, v.hashes[0]));
    assert_ne!(base.0, open(B256::repeat_byte(1), 0, blob, v.hashes[0]).0);
    assert_ne!(base.0, open(v.batch, 1, blob, v.hashes[0]).0);
    assert_ne!(base.0, open(v.batch, 0, blob, B256::repeat_byte(1)).0);
    let mut other = Box::new(*blob);
    other[131071] ^= 1;
    assert_ne!(base.0, open(v.batch, 0, &other, v.hashes[0]).0);
}
