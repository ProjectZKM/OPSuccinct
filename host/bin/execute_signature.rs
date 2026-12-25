//! Runs the signature guest ELF in the Ziren executor, checks that it commits
//! the journal `metis_signature::verify` returns, and reports the cycle
//! count.
//!
//! Without an archive it runs Metis's six-height signed history
//! (`spec/testvectors/requests/TestMaximumRecoveryRecords.json.gz`, with
//! key reveals) under Metis's journal for it
//! (`spec/testvectors/da/signature-public-values.json`). With a Metis history
//! archive it runs the heights `first..=last` of the archive's signed records
//! as a Batch of their own.
//!
//! ```sh
//! guest/build.sh signature
//! cargo run --release -p metis-host --bin execute-signature -- \
//!     guest/signature/target/mipsel-zkm-zkvm-elf/release/metis-signature-program \
//!     [archive first last]
//! ```
use alloy_primitives::{B256, hex};
use anyhow::Context;
use metis_protocol::{
    Hash, HeaderRoot, derive_block_id,
    normal::ReplayInputs,
    signature_batch::{SignaturePublicValues, append_auth_height, initial_auth_list_commitment},
};
use metis_signature::{
    HeightInput, SIGNATURE_PROOF_VERSION, ScheduleWitness, SignatureInput, verify,
};
use ssz::{Decode, Encode};
use std::io::Read;
use tree_hash::TreeHash;
use zkm_core_executor::{Executor, Program};
use zkm_pcs::ZKMCoreOpts;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let elf_path = args.next().unwrap_or_else(|| {
        "guest/signature/target/mipsel-zkm-zkvm-elf/release/metis-signature-program".into()
    });
    let elf = std::fs::read(&elf_path)
        .with_context(|| format!("read {elf_path} (guest/build.sh signature)"))?;
    let input = match args.next() {
        Some(archive) => {
            let first: u64 = args.next().context("first height")?.parse()?;
            let last: u64 = args.next().context("last height")?.parse()?;
            archive_batch(std::path::Path::new(&archive), first, last)?
        }
        None => recovery_records()?,
    };
    let expected = verify(&input)?;

    let mut executor = Executor::new(Program::from(&elf)?, ZKMCoreOpts::default());
    executor.write_vecs(&[bincode::serialize(&input)?]);
    executor.run_fast()?;
    anyhow::ensure!(
        executor.state.public_values_stream == expected,
        "guest journal differs from metis_signature::verify"
    );
    let bytes: usize = input.heights.iter().map(|h| h.record.len()).sum();
    println!(
        "{} heights ({bytes} record bytes): journal matches; cycles: {}",
        input.heights.len(),
        executor.state.global_clk
    );

    // Scopes the guest marks with `cycle-tracker-report-start/end: <name>`.
    let mut scopes: Vec<_> = executor.report.cycle_tracker.iter().collect();
    scopes.sort();
    for (name, cycles) in scopes {
        println!("  {name}: {cycles}");
    }
    Ok(())
}

/// Metis's six signed heights and its journal for them.
fn recovery_records() -> anyhow::Result<SignatureInput> {
    let mut json = String::new();
    flate2::read::GzDecoder::new(
        &include_bytes!("../../crates/da/tests/data/recovery-records.json.gz")[..],
    )
    .read_to_string(&mut json)?;
    let history: serde_json::Value = serde_json::from_str(&json)?;
    let heights = history["Steps"]
        .as_array()
        .context("Steps")?
        .iter()
        .map(|step| {
            let record = hex::decode(step["Record"].as_str().context("Record")?)?;
            HeightInput::from_signed_record(&record)
        })
        .collect::<anyhow::Result<_>>()?;
    let vector: serde_json::Value = serde_json::from_str(include_str!(
        "../../crates/da/tests/data/signature-public-values.json"
    ))?;

    let journal = hex::decode(vector["journal"].as_str().context("journal")?)?;

    // The history was made under version 1, with no upgrade.
    let schedule = ScheduleWitness {
        initial: 1,
        upgrades: vec![],
    };
    Ok(SignatureInput {
        schedule,
        journal,
        heights,
    })
}

/// The heights `first..=last` of a history archive as one Batch: its
/// journal is derived from the records, as a Manifest would commit it.
fn archive_batch(path: &std::path::Path, first: u64, last: u64) -> anyhow::Result<SignatureInput> {
    anyhow::ensure!(1 <= first && first <= last, "1 <= first <= last");
    let archive = metis_range::archive::Archive::open(path)?;
    let heights = (first..=last)
        .map(|h| HeightInput::from_signed_record(&archive.signed_record(h)?.as_ssz_bytes()))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let records = heights
        .iter()
        .map(|h| {
            ReplayInputs::from_ssz_bytes(&h.record)
                .map_err(|e| anyhow::anyhow!("record SSZ: {e:?}"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let (head, tail) = (&records[0], &records[records.len() - 1]);
    let network = B256::from(head.body.context.network_instance_id);
    let version = head.body.context.protocol_version;
    let parent_block_id = B256::from(head.header.parent_id);
    let mut auth = initial_auth_list_commitment(network, version, first, last, parent_block_id);
    for record in &records {
        auth = append_auth_height(auth, record.header.height, &record.auth_roots()?)?;
    }

    let journal = SignaturePublicValues {
        network_instance_id: network,
        protocol_version: version,
        signature_proof_version: SIGNATURE_PROOF_VERSION,
        start_height: first,
        end_height: last,
        parent_block_id,
        last_block_id: derive_block_id(HeaderRoot(Hash(tail.header.tree_hash_root().0)))
            .0
            .0
            .into(),
        auth_list_commitment: auth,
    }
    .encode()
    .to_vec();
    Ok(SignatureInput {
        schedule: archive.schedule()?,
        journal,
        heights,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The inputs this binary gives the guest pass the native check, for
    /// the journal they carry.
    #[test]
    fn recovery_records_verify_natively() {
        let input = recovery_records().unwrap();
        assert_eq!(input.heights.len(), 6);
        assert_eq!(verify(&input).unwrap()[..152], input.journal[..]);
    }

    fn archive_schedule(path: &std::path::Path) -> ScheduleWitness {
        let archive = metis_range::archive::Archive::open(path).unwrap();
        archive.schedule().unwrap()
    }

    #[test]
    fn archive_heights_verify_natively() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/range/tests/data/source-history.tar.gz");
        for (first, last) in [(1, 5), (3, 4)] {
            let input = archive_batch(&path, first, last).unwrap();
            let committed = verify(&input).unwrap();
            let schedule = archive_schedule(&path).open().unwrap().commitment;
            assert_eq!(committed[..152], input.journal[..]);
            assert_eq!(committed[152..], schedule[..]);
        }
    }
}
