//! Runs the DA guest ELF in the Ziren executor, checks that it commits the
//! same public values as `metis_da::verify`, and reports the cycle count.
//!
//! Without an archive it runs the Metis segment test vector (one blob). With
//! Metis's `spec/testvectors/settlement-capacity/history.tar.gz` it runs the
//! larger Batch of that archive (133 blobs) under the versioned hashes its
//! publisher recorded. KZG commitments and proofs come from `c-kzg`.
//!
//! ```sh
//! guest/build.sh da
//! cargo run --release -p metis-host --bin execute-da -- \
//!     guest/da/target/mipsel-zkm-zkvm-elf/release/metis-da-program [archive]
//! ```
use alloy_primitives::B256;
use anyhow::Context;
use metis_da::{
    DaInput, DaPublicValues, Manifest, ScheduleWitness, blob_hashes, kzg_witness, verify,
};
use zkm_core_executor::{Executor, Program};
use zkm_pcs::ZKMCoreOpts;

fn main() -> anyhow::Result<()> {
    let elf_path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "guest/da/target/mipsel-zkm-zkvm-elf/release/metis-da-program".into());
    let elf = std::fs::read(&elf_path)?;
    let input = match std::env::args().nth(2) {
        Some(archive) => capacity_batch(std::path::Path::new(&archive))?,
        None => segment_vector()?,
    };

    let expected = verify(&input)?;

    let stdin = stdin(&input)?;
    let mut executor = Executor::new(Program::from(&elf)?, ZKMCoreOpts::default());
    executor.write_vecs(&stdin);
    executor.run_fast()?;

    let committed = DaPublicValues::decode(&executor.state.public_values_stream)?;
    anyhow::ensure!(
        committed == expected,
        "guest public values differ from metis_da::verify"
    );
    println!(
        "public values match; blobs: {}; cycles: {}",
        input.blobs.len() / metis_da_blob::BLOB_BYTES,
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

/// The guest's read order: `read::<ScheduleWitness>()`, then four
/// `read_vec()`: `abi.encode(Manifest)`, the ordered blob versioned hashes,
/// the blobs, the KZG commitment and proof pairs.
fn stdin(input: &DaInput) -> anyhow::Result<Vec<Vec<u8>>> {
    Ok(vec![
        bincode::serialize(&input.schedule)?,
        input.manifest.clone(),
        input.blob_hashes.clone(),
        input.blobs.clone(),
        input.kzg.clone(),
    ])
}

/// The Metis segment test vector, with KZG proofs at its challenges.
fn segment_vector() -> anyhow::Result<DaInput> {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("../../crates/da/tests/data/manifest.json"))?;
    let manifest: Manifest = serde_json::from_value(v["Manifest"].clone())?;
    let published: Vec<B256> = serde_json::from_value(v["BlobVersionedHashes"].clone())?;

    // The vector was made under version 1, with no upgrade.
    let schedule = ScheduleWitness {
        initial: 1,
        upgrades: vec![],
    };
    input(
        schedule,
        &manifest,
        &published,
        include_bytes!("../../crates/da/tests/data/blob.bin").to_vec(),
    )
}

/// The input of a Batch whose blobs were published under `published`.
fn input(
    schedule: ScheduleWitness,
    manifest: &Manifest,
    published: &[B256],
    blobs: Vec<u8>,
) -> anyhow::Result<DaInput> {
    let manifest = manifest.abi_encode();
    let kzg = kzg_witness(&manifest, &blobs)?;
    anyhow::ensure!(
        blob_hashes(&kzg) == published.concat(),
        "the blobs are not the ones published"
    );
    Ok(DaInput {
        schedule,
        manifest,
        blob_hashes: published.concat(),
        blobs,
        kzg,
    })
}

/// The first Batch of Metis's settlement-capacity archive: the blobs of the
/// archive's Batches follow one another in `capacity.blobs`.
fn capacity_batch(path: &std::path::Path) -> anyhow::Result<DaInput> {
    let archive = metis_range::archive::Archive::open(path)?;
    let inputs: serde_json::Value = serde_json::from_slice(archive.read("capacity.inputs.json")?)?;
    let prepared = &inputs["Prepared"][0];
    let manifest: Manifest = serde_json::from_value(prepared["Manifest"].clone())?;
    let published: Vec<B256> = serde_json::from_value(prepared["BlobVersionedHashes"].clone())?;
    let blobs = archive
        .read("capacity.blobs")?
        .get(..published.len() * metis_da_blob::BLOB_BYTES)
        .context("capacity.blobs shorter than the Batch")?
        .to_vec();

    // The archive's network runs its Genesis protocol version throughout.
    let source: serde_json::Value = serde_json::from_slice(archive.read("source/manifest.json")?)?;
    let version = source["ProtocolVersion"]
        .as_u64()
        .context("ProtocolVersion")?;
    let schedule = ScheduleWitness {
        initial: version.try_into()?,
        upgrades: vec![],
    };
    input(schedule, &manifest, &published, blobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The inputs this binary gives the guest pass the native check, and the
    /// stdin holds the guest's five items in its read order.
    #[test]
    fn segment_vector_verifies_natively() {
        let input = segment_vector().unwrap();
        let public = verify(&input).unwrap();
        assert_eq!(public.blobCount, 1);
        let stdin = stdin(&input).unwrap();
        assert_eq!(stdin.len(), 5);
        assert_eq!(stdin[0], bincode::serialize(&input.schedule).unwrap());
        assert_eq!(stdin[1], input.manifest);
        assert_eq!(stdin[2], input.blob_hashes);
        assert_eq!(stdin[2].len(), 32);
        assert_eq!(stdin[3].len(), metis_da_blob::BLOB_BYTES);
        assert_eq!(stdin[4].len(), metis_da::KZG_BYTES_PER_BLOB);
    }

    /// Metis's settlement-capacity archive, when its checkout is beside this
    /// repository: 133 blobs with the publisher's hashes.
    #[test]
    fn capacity_batch_verifies_natively() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../metis/spec/testvectors/settlement-capacity/history.tar.gz");
        if !path.exists() {
            eprintln!("skipped: {} not found", path.display());
            return;
        }
        let input = capacity_batch(&path).unwrap();
        assert_eq!(input.blob_hashes.len(), 133 * 32);
        let public = verify(&input).unwrap();
        assert_eq!(public.blobCount, 133);
        assert_eq!((public.startHeight, public.endHeight), (1, 39));
    }
}
