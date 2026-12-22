//! Prints the proof configuration of the built guests and a network's
//! Genesis files, without a database, an L1 or a Metis node: the four
//! program keys, the rollup configuration and its hash, as JSON.
//!
//! Metis's `SetProofConfig` script takes the output, checks it against the
//! settlement and gives the call that sets it.
use alloy_primitives::B256;
use anyhow::{Context, Result};
use clap::Parser;
use metis_prover::{
    inputs, proof_config,
    proving::{AggregationMode, Backend, Elfs, Network, Prover},
    service::commitments,
};
use metis_range::Schedule;
use std::path::PathBuf;

#[derive(Parser)]
#[command(about = "Print the proof configuration of the guests and a network")]
struct Args {
    /// Directory of the network's Genesis files: `manifest.json` and
    /// `authority.json`.
    #[arg(long, env = "NETWORK_DIR")]
    network_dir: PathBuf,
    /// Execution height of Metis Genesis.
    #[arg(long, env = "EXECUTION_GENESIS", default_value_t = 0)]
    execution_genesis: u64,
    /// `L1Settlement.outboxDomain`, for a network with an Outbox.
    #[arg(long, env = "OUTBOX_DOMAIN")]
    outbox_domain: Option<B256>,
    /// `L1Settlement.successorOutboxDomain`, with `--outbox-activation`.
    #[arg(
        long,
        env = "SUCCESSOR_OUTBOX_DOMAIN",
        requires_all = ["outbox_domain", "outbox_activation"]
    )]
    successor_outbox_domain: Option<B256>,
    /// `L1Settlement.outboxActivationE`: the execution height at which the
    /// successor domain takes effect.
    #[arg(long, env = "OUTBOX_ACTIVATION", requires = "successor_outbox_domain")]
    outbox_activation: Option<u64>,
    /// Guest ELFs, as built by `guest/build.sh`.
    #[arg(
        long,
        env = "DA_ELF",
        default_value = "guest/da/target/mipsel-zkm-zkvm-elf/release/metis-da-program"
    )]
    da_elf: PathBuf,
    #[arg(
        long,
        env = "SIGNATURE_ELF",
        default_value = "guest/signature/target/mipsel-zkm-zkvm-elf/release/metis-signature-program"
    )]
    signature_elf: PathBuf,
    #[arg(
        long,
        env = "RANGE_ELF",
        default_value = "guest/range/target/mipsel-zkm-zkvm-elf/release/metis-range-program"
    )]
    range_elf: PathBuf,
    #[arg(
        long,
        env = "AGGREGATION_ELF",
        default_value = "guest/aggregation/target/mipsel-zkm-zkvm-elf/release/metis-aggregation-program"
    )]
    aggregation_elf: PathBuf,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let read = |name: &str| {
        let path = args.network_dir.join(name);
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))
    };
    let outbox = args.outbox_domain.map(|initial| Schedule {
        initial,
        successor: args.outbox_activation.zip(args.successor_outbox_domain),
    });
    let rollup = inputs::rollup_config(
        &read("manifest.json")?,
        &read("authority.json")?,
        args.execution_genesis,
        outbox,
    )?;

    // Only sets the programs up, for their keys: nothing is proven.
    let prover = Prover::new(
        Backend::Cpu,
        AggregationMode::Groth16,
        &Network {
            endpoint: None,
            token_file: None,
            timeout: None,
        },
        None,
        None,
        Elfs {
            da: &args.da_elf,
            signature: &args.signature_elf,
            range: &args.range_elf,
            aggregation: &args.aggregation_elf,
        },
    )?;
    let document = proof_config::document(&commitments(&prover, &rollup), &rollup);
    println!("{}", serde_json::to_string_pretty(&document)?);
    Ok(())
}
