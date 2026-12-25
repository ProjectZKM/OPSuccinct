//! Database layer against a real Postgres. Runs when `TEST_DATABASE_URL` is
//! set, e.g. `postgres://postgres:prover@127.0.0.1:55439/prover`; each test
//! uses its own settlement address, so they can share one database.
use alloy_primitives::{Address, B256};
use metis_prover::db::{Commitments, Db, RequestMode, RequestStatus, RequestType};

async fn db(tag: u8) -> Option<Db> {
    db_in(tag, RequestMode::Mock).await
}

async fn db_in(tag: u8, mode: RequestMode) -> Option<Db> {
    let url = std::env::var("TEST_DATABASE_URL").ok()?;
    let settlement = Address::repeat_byte(tag).create(std::process::id() as u64);
    Some(
        Db::connect(&url, 31337, settlement, mode)
            .await
            .expect("connect"),
    )
}

fn commitments(x: u8) -> Commitments {
    Commitments {
        da_vkey: B256::repeat_byte(x),
        signature_vkey: B256::repeat_byte(x + 4),
        range_vkey: B256::repeat_byte(x + 1),
        aggregation_vkey: B256::repeat_byte(x + 2),
        config_hash: B256::repeat_byte(x + 3),
        proof_config_hash: B256::repeat_byte(x + 5),
    }
}

#[tokio::test]
async fn chain_lock_is_exclusive() {
    let Some(db) = db(1).await else { return };
    db.lock().await.unwrap();
    assert!(db.lock().await.is_err(), "a second holder took the lock");
    db.unlock().await.unwrap();
    db.lock().await.unwrap();
    db.unlock().await.unwrap();
}

#[tokio::test]
async fn request_lifecycle() {
    let Some(db) = db(2).await else { return };
    let c = commitments(0x10);
    let batch = B256::repeat_byte(0xba);
    let da = db
        .insert_request(RequestType::Da, 1, 39, &[batch], None, &c)
        .await
        .unwrap();
    let range = db
        .insert_request(RequestType::Range, 1, 10, &[batch], None, &c)
        .await
        .unwrap();
    let agg = db
        .insert_request(
            RequestType::Aggregation,
            1,
            39,
            &[batch],
            Some(B256::ZERO),
            &c,
        )
        .await
        .unwrap();

    // Aggregations first, then the lowest heights.
    assert_eq!(db.next_unrequested(&c).await.unwrap().unwrap().id, agg);
    assert!(
        db.transition(agg, RequestStatus::Unrequested, RequestStatus::Cancelled)
            .await
            .unwrap()
    );

    // Then the lowest heights, DA before range at the same height.
    let next = db.next_unrequested(&c).await.unwrap().unwrap();
    assert_eq!(next.id, da);

    // Another signature program alone is another set of requests.
    let other_signature = Commitments {
        signature_vkey: B256::repeat_byte(0x99),
        ..c
    };
    assert!(
        db.next_unrequested(&other_signature)
            .await
            .unwrap()
            .is_none()
    );

    // Other program keys see nothing.
    assert!(
        db.next_unrequested(&commitments(0x20))
            .await
            .unwrap()
            .is_none()
    );

    // Proving: only one transition wins.
    assert!(
        db.transition(
            da,
            RequestStatus::Unrequested,
            RequestStatus::WitnessGeneration
        )
        .await
        .unwrap()
    );
    assert!(
        !db.transition(
            da,
            RequestStatus::Unrequested,
            RequestStatus::WitnessGeneration
        )
        .await
        .unwrap()
    );
    assert_eq!(db.in_progress().await.unwrap(), 1);
    assert!(
        db.transition(da, RequestStatus::WitnessGeneration, RequestStatus::Prove)
            .await
            .unwrap()
    );
    db.complete(da, b"values", None, b"proof", Some(42), 7)
        .await
        .unwrap();
    let live = db.live_requests(RequestType::Da, 0, &c).await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].status, RequestStatus::Complete);
    assert_eq!(live[0].public_values.as_deref(), Some(&b"values"[..]));
    assert_eq!(live[0].batch_ids(), vec![batch]);

    // Failures count per heights and Batches.
    db.fail(range, "boom").await.unwrap();

    // ... and per programs: a failure under other keys is not one of these.
    assert_eq!(
        db.failures(
            RequestType::Range,
            1,
            10,
            &[batch],
            None,
            &commitments(0x11)
        )
        .await
        .unwrap(),
        0
    );
    assert_eq!(
        db.failures(RequestType::Range, 1, 10, &[batch], None, &c)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        db.failures(RequestType::Range, 1, 10, &[B256::ZERO], None, &c)
            .await
            .unwrap(),
        0
    );
    assert!(
        db.live_requests(RequestType::Range, 0, &c)
            .await
            .unwrap()
            .is_empty()
    );

    // Settled heights are cancelled; a restart cancels in-flight work.
    let again = db
        .insert_request(RequestType::Range, 1, 10, &[batch], None, &c)
        .await
        .unwrap();
    assert!(
        db.transition(again, RequestStatus::Unrequested, RequestStatus::Prove)
            .await
            .unwrap()
    );
    assert_eq!(db.cancel_interrupted().await.unwrap(), 1);
    assert_eq!(db.cancel_settled(39).await.unwrap(), 1); // the completed DA proof
    assert!(
        db.live_requests(RequestType::Da, 0, &c)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn failures_count_proofs_under_one_checkpoint() {
    let Some(db) = db(4).await else { return };
    let c = commitments(0x30);
    let batches = [B256::repeat_byte(0xbc)];
    let (old, new) = (B256::repeat_byte(1), B256::repeat_byte(2));
    let failures =
        |checkpoint| db.failures(RequestType::Aggregation, 1, 39, &batches, checkpoint, &c);
    let ask = |checkpoint| {
        db.insert_request(
            RequestType::Aggregation,
            1,
            39,
            &batches,
            Some(checkpoint),
            &c,
        )
    };

    // An input that could not be built is not an attempt.
    let id = ask(old).await.unwrap();
    db.fail_input(id, "state pruned").await.unwrap();
    assert_eq!(failures(Some(old)).await.unwrap(), 0);
    assert!(
        db.live_requests(RequestType::Aggregation, 0, &c)
            .await
            .unwrap()
            .is_empty()
    );

    // A failed proof is, under its checkpoint only.
    let id = ask(old).await.unwrap();
    db.fail(id, "boom").await.unwrap();
    assert_eq!(failures(Some(old)).await.unwrap(), 1);
    assert_eq!(failures(Some(new)).await.unwrap(), 0);
    assert_eq!(failures(None).await.unwrap(), 0);
}

#[tokio::test]
async fn only_rejections_count_against_a_batch() {
    let Some(db) = db(6).await else { return };
    let c = commitments(0x60);
    let (bad, good) = (B256::repeat_byte(0xd1), B256::repeat_byte(0xd2));
    let ask = |t, batch: B256| {
        let (db, c) = (&db, &c);
        async move {
            db.insert_request(t, 1, 39, &[batch], None, c)
                .await
                .unwrap()
        }
    };
    assert_eq!(db.batch_rejections(bad, &c).await.unwrap(), 0);

    // A proof that failed while proving and an input that could not be
    // built say nothing about the Batch.
    for _ in 0..3 {
        let id = ask(RequestType::Da, bad).await;
        db.fail(id, "prover out of memory").await.unwrap();
    }

    let id = ask(RequestType::Signature, bad).await;
    db.fail(id, "the node has no signed record of height 7")
        .await
        .unwrap();
    let id = ask(RequestType::Range, bad).await;
    db.fail_input(id, "state pruned").await.unwrap();
    assert_eq!(db.batch_rejections(bad, &c).await.unwrap(), 0);

    // A rejection does, of its Batch only, and it is an attempt of its
    // request like any failed proof.
    let before = db
        .failures(RequestType::Da, 1, 39, &[bad], None, &c)
        .await
        .unwrap();
    for _ in 0..2 {
        let id = ask(RequestType::Da, bad).await;
        db.reject(id, "blobs do not decode").await.unwrap();
    }

    assert_eq!(db.batch_rejections(bad, &c).await.unwrap(), 2);
    assert_eq!(db.batch_rejections(good, &c).await.unwrap(), 0);
    assert_eq!(
        db.failures(RequestType::Da, 1, 39, &[bad], None, &c)
            .await
            .unwrap(),
        before + 2
    );
}

#[tokio::test]
async fn index_and_frontier_queries() {
    let Some(db) = db(3).await else { return };
    let parent = B256::repeat_byte(0x01);
    for (id, blobs) in [(0xa1u8, 3u32), (0xa2, 1)] {
        db.insert_batch(
            B256::repeat_byte(id),
            b"m",
            1,
            39,
            parent,
            B256::repeat_byte(0x02),
            blobs,
            5,
        )
        .await
        .unwrap();
    }

    // Same event twice: no duplicate.
    db.insert_batch(
        B256::repeat_byte(0xa2),
        b"m",
        1,
        39,
        parent,
        B256::repeat_byte(0x02),
        1,
        5,
    )
    .await
    .unwrap();
    let at = db.batches_at(1, parent).await.unwrap();
    assert_eq!(at.len(), 2);
    assert_eq!(at[0].batch_id, vec![0xa2; 32], "fewest blobs first");
    assert!(db.batches_at(1, B256::ZERO).await.unwrap().is_empty());

    // Two publications of one Batch, the later L1 block inserted first, and
    // the first one seen twice.
    let batch = B256::repeat_byte(0xa2);
    let publish = |tx: u8, log: u64, offset: u32, hashes: Vec<B256>, block: u64| {
        let db = &db;
        async move {
            db.insert_publication(
                batch,
                B256::repeat_byte(tx),
                log,
                offset,
                &hashes,
                block,
                B256::ZERO,
                1000 + block,
            )
            .await
            .unwrap()
        }
    };
    publish(0xc2, 0, 0, vec![B256::repeat_byte(7)], 7).await;
    publish(
        0xc1,
        3,
        1,
        vec![B256::repeat_byte(8), B256::repeat_byte(9)],
        6,
    )
    .await;
    publish(
        0xc1,
        3,
        1,
        vec![B256::repeat_byte(8), B256::repeat_byte(9)],
        6,
    )
    .await;
    let pubs = db.publications(batch).await.unwrap();
    assert_eq!(pubs.len(), 2);

    // In L1 order.
    assert_eq!(pubs[0].tx_hash, vec![0xc1; 32]);
    assert_eq!((pubs[0].log_index, pubs[0].blob_offset), (3, 1));
    assert_eq!(pubs[0].versioned_hashes, vec![vec![8u8; 32], vec![9u8; 32]]);
    assert_eq!(pubs[1].versioned_hashes, vec![vec![7u8; 32]]);
    assert_eq!(pubs[1].l1_block_time, 1007);

    // Together they publish the three blobs of a Batch; the later completes it.
    let done = metis_prover::l1::published(3, &pubs).unwrap().unwrap();
    assert_eq!(done.completed_by, 1);
    assert_eq!(done.hashes, [7u8, 8, 9].map(B256::repeat_byte).to_vec());
    assert!(
        db.publications(B256::repeat_byte(0xa3))
            .await
            .unwrap()
            .is_empty()
    );

    let registry = Address::repeat_byte(9).create(std::process::id() as u64);
    assert!(db.latest_checkpoint(registry).await.unwrap().is_none());
    db.insert_checkpoint(registry, B256::repeat_byte(1), 1, 32, 7)
        .await
        .unwrap();
    db.insert_checkpoint(registry, B256::repeat_byte(2), 2, 64, 8)
        .await
        .unwrap();
    let second = metis_prover::history::Registered {
        id: B256::repeat_byte(2),
        epoch: 2,
        slot: 64,
    };
    assert_eq!(db.latest_checkpoint(registry).await.unwrap(), Some(second));
    assert_eq!(
        db.checkpoint(registry, second.id).await.unwrap(),
        Some(second)
    );
    assert_eq!(
        db.checkpoint(registry, B256::repeat_byte(1))
            .await
            .unwrap()
            .map(|c| c.slot),
        Some(32)
    );
    assert!(
        db.checkpoint(registry, B256::repeat_byte(3))
            .await
            .unwrap()
            .is_none()
    );

    assert_eq!(db.cursor().await.unwrap(), None);
    db.set_cursor(100).await.unwrap();
    db.set_cursor(120).await.unwrap();
    assert_eq!(db.cursor().await.unwrap(), Some(120));
}

/// The signature proof of a Batch is a request of its own kind beside the
/// Batch's DA proof: same heights and Batch, stored and found separately.
#[tokio::test]
async fn signature_requests_are_per_batch() {
    let Some(db) = db(5).await else { return };
    let c = commitments(0x40);
    let batch = B256::repeat_byte(0xbb);
    let ask = |t| db.insert_request(t, 1, 39, std::slice::from_ref(&batch), None, &c);
    let da = ask(RequestType::Da).await.unwrap();
    let signature = ask(RequestType::Signature).await.unwrap();
    assert_ne!(da, signature);

    let live = db
        .live_requests(RequestType::Signature, 0, &c)
        .await
        .unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, signature);
    assert_eq!(live[0].req_type, RequestType::Signature);
    assert_eq!(live[0].batch_ids(), vec![batch]);

    // The DA proof is started first at the same heights.
    assert_eq!(db.next_unrequested(&c).await.unwrap().unwrap().id, da);

    // A failed signature proof counts for that kind only.
    db.fail(signature, "the node has no signed record of height 7")
        .await
        .unwrap();
    let failures = |t| db.failures(t, 1, 39, std::slice::from_ref(&batch), None, &c);
    assert_eq!(failures(RequestType::Signature).await.unwrap(), 1);
    assert_eq!(failures(RequestType::Da).await.unwrap(), 0);
    assert!(
        db.live_requests(RequestType::Signature, 0, &c)
            .await
            .unwrap()
            .is_empty()
    );

    // An unavailable input is not counted.
    let again = ask(RequestType::Signature).await.unwrap();
    db.fail_input(again, "node unreachable").await.unwrap();
    assert_eq!(failures(RequestType::Signature).await.unwrap(), 1);
}

#[tokio::test]
async fn a_service_sees_the_requests_of_its_mode_only() {
    let (Some(mock), Some(real)) = (
        db_in(0x77, RequestMode::Mock).await,
        db_in(0x77, RequestMode::Real).await,
    ) else {
        return;
    };
    let c = commitments(0x70);
    let batch = B256::repeat_byte(0x71);
    let ask = |db: &Db| {
        let db = db.clone();
        async move {
            db.insert_request(RequestType::Da, 1, 39, &[batch], None, &c)
                .await
                .unwrap()
        }
    };

    // A mock proof that is complete, and a mock request not yet started.
    let proven = ask(&mock).await;
    mock.transition(proven, RequestStatus::Unrequested, RequestStatus::Complete)
        .await
        .unwrap();
    let waiting = ask(&mock).await;
    let live = |db: &Db| {
        let db = db.clone();
        async move {
            let live = db.live_requests(RequestType::Da, 0, &c).await.unwrap();
            live.iter().map(|r| r.id).collect::<Vec<_>>()
        }
    };
    assert_eq!(live(&mock).await, [proven, waiting]);
    assert!(live(&real).await.is_empty());
    assert!(real.next_unrequested(&c).await.unwrap().is_none());

    // Nor do the failures of one mode count against the other.
    mock.reject(waiting, "bad publication").await.unwrap();
    let failures = |db: &Db| {
        let db = db.clone();
        async move {
            (
                db.failures(RequestType::Da, 1, 39, &[batch], None, &c)
                    .await
                    .unwrap(),
                db.batch_rejections(batch, &c).await.unwrap(),
            )
        }
    };
    assert_eq!(failures(&mock).await, (1, 1));
    assert_eq!(failures(&real).await, (0, 0));

    let asked = ask(&real).await;
    assert_eq!(live(&real).await, [asked]);
    assert_eq!(real.next_unrequested(&c).await.unwrap().unwrap().id, asked);
}

#[tokio::test]
async fn a_settlement_that_left_the_chain_is_sent_again() {
    let Some(db) = db(0x88).await else {
        return;
    };
    let c = commitments(0x80);
    let batch = B256::repeat_byte(0x81);
    let settle = |start: u64, end: u64, tx: u8| {
        let db = db.clone();
        async move {
            let id = db
                .insert_request(RequestType::Aggregation, start, end, &[batch], None, &c)
                .await
                .unwrap();
            db.relayed(id, B256::repeat_byte(tx)).await.unwrap();
            id
        }
    };
    let first = settle(1, 39, 0xa1).await;
    let second = settle(40, 78, 0xa2).await;

    // The cursor is past both: nothing is above it.
    assert!(db.relayed_above(78).await.unwrap().is_empty());

    // Back before the second: that one, with its transaction.
    assert_eq!(
        db.relayed_above(39).await.unwrap(),
        [(second, B256::repeat_byte(0xa2))]
    );
    assert_eq!(db.relayed_above(0).await.unwrap().len(), 2);

    db.unrelay(second).await.unwrap();
    assert_eq!(db.relayed_above(39).await.unwrap(), []);
    let live = db
        .live_requests(RequestType::Aggregation, 39, &c)
        .await
        .unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, second);
    assert_eq!(live[0].status, RequestStatus::Complete);

    // A request that is not recorded as settled is not touched.
    db.unrelay(second).await.unwrap();
    assert_eq!(
        db.relayed_above(0).await.unwrap(),
        [(first, B256::repeat_byte(0xa1))]
    );
}
