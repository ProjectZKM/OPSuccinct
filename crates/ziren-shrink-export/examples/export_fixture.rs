//! Prove a guest with the pinned Ziren (or replay a saved proof) and export a
//! complete verifier fixture: `machine/` (trusted metadata and markers),
//! `raw.bin` (profile-encoded proof), `depth-first.bin` (the proof as one
//! packet), `first.bin` and `second.bin` (the two packets the prover service
//! submits, the second with a zero sender), `whir-input.json` (what the WHIR
//! opening is verified from, for the Solidity component tests) and
//! `statement.json`.
//!
//! The trusted verifier data is derived from the proof's own key, which is
//! only acceptable for local reproduction. Production exports must use the
//! independently approved key and statement.
//!
//! Usage:
//!   export_fixture prove <guest.elf> <out> [u32 input] [--derived]
//!   export_fixture replay <dir with shrink.bin application_vk.bin public_values.bin> <out> [--derived]
//!   export_fixture shrink <compressed proof.bin> <guest.elf> <public_values.bin> <out> [--derived]
//!   export_fixture verify-packet <fixture dir> <packet> [--derived]
//!
//! `verify-packet` exits non-zero when the packet is rejected.
//!
//! `shrink` accepts a saved SDK `ZKMProofWithPublicValues` holding a compressed
//! proof (such as an EthProofs block proof) and runs only the compact shrink.
use anyhow::Context;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use ziren_shrink_export::{
    machine,
    wire::{Mode, Profile},
};
use zkm_core_executor::ZKMContext;
use zkm_core_machine::io::ZKMStdin;
use zkm_core_machine::reduce::ZKMReduceProof;
use zkm_pcs::{
    shrink::{CompactShrink, Keccak256Suite, ShrinkVerifierData},
    ZKMProverOpts,
};
use zkm_primitives::io::ZKMPublicValues;
use zkm_prover::{
    components::DefaultProverComponents, CompressedSC, HashableKey, ZKMProver, ZKMVerifyingKey,
};

type Shrink = CompactShrink<Keccak256Suite>;

const USAGE: &str = "usage: export_fixture prove <elf> <out> [input] [--derived] \
     | replay <dir> <out> [--derived] \
     | shrink <proof.bin> <elf> <public_values.bin> <out> [--derived] \
     | verify-packet <fixture dir> <packet> [--derived]";

fn main() -> anyhow::Result<ExitCode> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let derived = args.iter().any(|a| a == "--derived");
    args.retain(|a| a != "--derived");
    let mode = args.first().map(String::as_str).context(USAGE)?;

    // Index of the output directory, for the modes that write one.
    let (required, out_index) = match mode {
        "prove" | "replay" => (3, Some(2)),
        "shrink" => (5, Some(4)),
        "verify-packet" => (3, None),
        other => anyhow::bail!("unknown mode {other}\n{USAGE}"),
    };
    anyhow::ensure!(args.len() >= required, "{USAGE}");
    let out = out_index.map(|i| PathBuf::from(&args[i]));
    if let Some(out) = &out {
        machine::ensure_outside_repository(&std::path::absolute(out)?)?;
        std::fs::create_dir_all(out)?;
    }

    let started = std::time::Instant::now();
    let prover = ZKMProver::<DefaultProverComponents>::uninitialized_with(Some(true));
    let Some(out) = out else {
        // verify-packet: decode a profile packet against the fixture's proof
        // geometry and run native verification.
        let dir = Path::new(&args[1]);
        let shrink: ZKMReduceProof<Shrink> =
            bincode::deserialize(&std::fs::read(dir.join("shrink.bin"))?)?;
        let vk: ZKMVerifyingKey =
            bincode::deserialize(&std::fs::read(dir.join("application_vk.bin"))?)?;
        let public_values = read_public_values(&dir.join("public_values.bin"))?;
        let profile = Profile::from_trusted_proof(&shrink.vk, &shrink.proof, Mode::Raw, derived)?;
        let mut candidate = shrink.clone();
        candidate.proof = match profile.decode(&std::fs::read(&args[2])?) {
            Ok(proof) => proof,
            Err(e) => {
                println!("decode-rejected: {e}");
                return Ok(ExitCode::FAILURE);
            }
        };
        let trusted = ShrinkVerifierData::from_trusted_key(shrink.vk.clone());
        return Ok(
            match prover.verify_shrink_with::<Shrink>(&candidate, &vk, &trusted, &public_values) {
                Ok(()) => {
                    println!("native-accepted");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    println!("native-rejected: {e}");
                    ExitCode::FAILURE
                }
            },
        );
    };
    let (shrink, vk, public_values): (ZKMReduceProof<Shrink>, ZKMVerifyingKey, ZKMPublicValues) =
        match mode {
            "prove" => {
                let elf = std::fs::read(&args[1])?;
                let input: u32 = args.get(3).map(|s| s.parse()).transpose()?.unwrap_or(10);
                let (_, pk, program, vk) = prover.setup(&elf);
                let mut stdin = ZKMStdin::new();
                stdin.write(&input);
                let opts = ZKMProverOpts::default();
                let core = prover.prove_core(&pk, program, &stdin, opts, ZKMContext::default())?;
                eprintln!("core proved in {:?}", started.elapsed());
                let public_values = core.public_values.clone();
                let compressed = prover.compress(&vk, core, vec![], opts)?;
                eprintln!("compressed in {:?}", started.elapsed());
                let shrink = prover.shrink_with::<Shrink>(compressed, opts)?;
                eprintln!("shrunk in {:?}", started.elapsed());
                (shrink, vk, public_values)
            }
            "shrink" => {
                let bytes = std::fs::read(&args[1])?;
                // SDK wrapper: ZKMProof enum tag (1 = Compressed) precedes the
                // boxed reduce proof; public values and version follow it.
                // A bare reduce proof has no tag and is read whole.
                let head = bytes
                    .get(..4)
                    .context("proof file is shorter than 4 bytes")?;
                let tag = u32::from_le_bytes(head.try_into()?);
                let compressed: ZKMReduceProof<CompressedSC> = match tag {
                    1 => bincode::deserialize(&bytes[4..])?,
                    _ => bincode::deserialize(&bytes)?,
                };
                let elf = std::fs::read(&args[2])?;
                let (_, _, _, vk) = prover.setup(&elf);
                eprintln!("guest setup done in {:?}", started.elapsed());
                let public_values = read_public_values(Path::new(&args[3]))?;
                let opts = ZKMProverOpts::default();
                let shrink = prover.shrink_with::<Shrink>(compressed, opts)?;
                eprintln!("shrunk in {:?}", started.elapsed());
                (shrink, vk, public_values)
            }
            "replay" => {
                let dir = Path::new(&args[1]);
                let shrink = bincode::deserialize(&std::fs::read(dir.join("shrink.bin"))?)?;
                let vk = bincode::deserialize(&std::fs::read(dir.join("application_vk.bin"))?)?;
                let public_values = read_public_values(&dir.join("public_values.bin"))?;
                (shrink, vk, public_values)
            }
            _ => unreachable!("mode was validated above"),
        };

    let trusted = ShrinkVerifierData::from_trusted_key(shrink.vk.clone());

    // The verification also gives the query indices the depth-first packet
    // is written from, and has Ziren write `whir-input.json`.
    let whir_input = out.join("whir-input.json");
    if whir_input.exists() {
        std::fs::remove_file(&whir_input)?;
    }
    std::env::set_var("ZIREN_WHIR_EXPORT_DIR", &out);
    let (verified, query_indices) = zkm_pcs::whir::export::with_query_indices(|| {
        prover.verify_shrink_with::<Shrink>(&shrink, &vk, &trusted, &public_values)
    });
    verified?;
    // Ziren only logs a failed write.
    anyhow::ensure!(whir_input.is_file(), "Ziren wrote no whir-input.json");
    eprintln!("native verification passed in {:?}", started.elapsed());

    // Keep the shrunk proof and keys so later exports can `replay` without proving.
    std::fs::write(out.join("shrink.bin"), bincode::serialize(&shrink)?)?;
    std::fs::write(out.join("application_vk.bin"), bincode::serialize(&vk)?)?;
    std::fs::write(
        out.join("public_values.bin"),
        bincode::serialize(&public_values)?,
    )?;
    machine::export(
        &out.join("machine"),
        &prover,
        &shrink,
        &vk,
        &trusted,
        &public_values,
        derived,
    )?;
    let profile = Profile::from_trusted_proof(&shrink.vk, &shrink.proof, Mode::Raw, derived)?;
    let packet = profile.encode(&shrink.proof)?;
    let statement = serde_json::json!({
        "output_digest": format!("0x{}", hex::encode(public_values.hash())),
        // The key a caller passes as `programVKey`. The machine description
        // does not hold it: a verifier is built for no one program.
        "program_vkey": vk.bytes32(),
        "profile_id": format!("0x{}", hex::encode(profile.id())),
        "field_count": profile.field_count,
        "hash_count": profile.digest_references,
        "derived_sumchecks": derived,
        "packet_bytes": packet.len(),
    });
    std::fs::write(
        out.join("statement.json"),
        serde_json::to_vec_pretty(&statement)?,
    )?;

    // Every mode variant gets a packet and manifest for the Solidity reader's
    // parity tests. `raw.bin` is the variant that `statement.json` describes.
    for (name, mode, variant_derived) in [
        ("raw", Mode::Raw, derived),
        ("shared", Mode::Shared, derived),
        ("dag", Mode::Dag, derived),
        ("dag-derived", Mode::Dag, true),
    ] {
        write_variant(&out, name, &shrink, mode, variant_derived)?;
    }

    // The raw packet with one Merkle multiproof per oracle, and what the
    // prover service submits: the same in two packets.
    let depth_first = profile.encode_depth_first(&shrink.proof, &query_indices)?;
    std::fs::write(out.join("depth-first.bin"), &depth_first)?;
    eprintln!("depth-first packet: {} bytes", depth_first.len());
    let split = profile.encode_split(&shrink.proof, &query_indices)?;
    std::fs::write(out.join("first.bin"), &split.first)?;
    std::fs::write(out.join("second.bin"), &split.second)?;
    eprintln!(
        "two packets: {} and {} bytes, claims 0x{}",
        split.first.len(),
        split.second.len(),
        hex::encode(split.claims)
    );
    eprintln!(
        "exported {} packet bytes ({} fields, {} hashes) to {} in {:?}",
        packet.len(),
        profile.field_count,
        profile.digest_references,
        out.display(),
        started.elapsed()
    );
    Ok(ExitCode::SUCCESS)
}

/// Writes `<name>.bin` (the packet) and `<name>.json` (its manifest) for one mode.
fn write_variant(
    out: &Path,
    name: &str,
    shrink: &ZKMReduceProof<Shrink>,
    mode: Mode,
    derived: bool,
) -> anyhow::Result<()> {
    let variant = Profile::from_trusted_proof(&shrink.vk, &shrink.proof, mode, derived)?;
    let bytes = variant.encode(&shrink.proof)?;
    std::fs::write(out.join(format!("{name}.bin")), &bytes)?;
    let leaves: Vec<_> = variant
        .leaves
        .iter()
        .map(|leaf| {
            serde_json::json!({
                "field_start": leaf.field_start,
                "field_count": leaf.field_count,
            })
        })
        .collect();
    let manifest = serde_json::json!({
        "mode": mode as u8,
        "derived_sumchecks": derived,
        "profile_id": format!("0x{}", hex::encode(variant.id())),
        "field_count": variant.field_count,
        "digest_references": variant.digest_references,
        "leaf_count": leaves.len(),
        "leaves": leaves,
        "witness_digest": format!("0x{}", hex::encode(variant.witness_digest(&shrink.proof)?)),
        "packet_bytes": bytes.len(),
    });
    std::fs::write(
        out.join(format!("{name}.json")),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}

/// Public values saved either bincode-encoded (SDK and this tool) or as the raw
/// committed buffer (older fixtures). The bincode form must span the whole
/// file; anything else is read as the raw buffer.
fn read_public_values(path: &Path) -> anyhow::Result<ZKMPublicValues> {
    let raw = std::fs::read(path)?;
    let exact = bincode::deserialize::<ZKMPublicValues>(&raw)
        .ok()
        .filter(|values| bincode::serialize(values).is_ok_and(|bytes| bytes == raw));
    Ok(exact.unwrap_or_else(|| ZKMPublicValues::from(&raw)))
}
