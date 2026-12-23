//! The proof configuration as the document the deployment script of
//! `MetisZirenVerifier` reads (`contracts/metis-verifier`): the program keys
//! and configuration hash the verifier pins, and the configuration that hash
//! is of, field by field as `MetisConfig` and `L1Authority` of
//! `MetisConfig.sol`.
//!
//! Integers are decimal strings, since an epoch can be `u64::MAX`. An absent
//! value is zero with its flag false, as it is hashed.
//!
//! Also the hashes Metis `L1Settlement` knows the configuration by, as
//! `MetisConfig.sol` computes them.
use crate::contracts::Programs;
use alloy_primitives::{B256, hex, keccak256};
use alloy_sol_types::SolValue;
use metis_protocol::l1::Authority;
use metis_range::{RollupConfig, authority_words};
use serde_json::{Value, json};

/// `L1Authority`, from the words the authority hash is over.
fn authority(a: &Authority) -> Value {
    let w = authority_words(a);
    let forks: Vec<Value> = w
        .blobForks
        .iter()
        .map(|f| {
            json!({
                "hasTime": f.hasTime,
                "time": f.time.to_string(),
                "hasSchedule": f.hasSchedule,
                "max": f.max.to_string(),
                "baseFeeUpdateFraction": f.baseFeeUpdateFraction.to_string(),
            })
        })
        .collect();
    json!({
        "preset": w.preset.to_string(),
        "chainId": w.chainId.to_string(),
        "executionGenesis": hex::encode_prefixed(w.executionGenesis),
        "genesisTime": w.genesisTime.to_string(),
        "genesisValidatorsRoot": hex::encode_prefixed(w.genesisValidatorsRoot),
        "slotSeconds": w.slotSeconds.to_string(),
        "fuluEpoch": w.fuluEpoch.to_string(),
        "gloasEpoch": w.gloasEpoch.to_string(),
        "checkpoint": hex::encode_prefixed(w.checkpoint),
        "forkVersion": hex::encode_prefixed(w.forkVersion),
        "hasGloasVersion": w.hasGloasVersion,
        "gloasVersion": hex::encode_prefixed(w.gloasVersion),
        "hasOsaka": w.hasOsaka,
        "osakaTime": w.osakaTime.to_string(),
        "hasAmsterdam": w.hasAmsterdam,
        "amsterdamTime": w.amsterdamTime.to_string(),
        "blobForks": forks,
    })
}

/// The document of the configuration requests are made under.
pub fn document(p: &Programs, r: &RollupConfig) -> Value {
    json!({
        "programs": {
            "aggregationVkey": p.aggregation_vkey,
            "rangeVkeyCommitment": p.range_vkey,
            "daVkeyCommitment": p.da_vkey,
            "signatureVkeyCommitment": p.signature_vkey,
            "configHash": p.config_hash,
        },
        "config": {
            "chainId": r.chain_id.to_string(),
            "executionGenesis": r.execution_genesis.to_string(),
            "authority": authority(&r.authority),
        },
    })
}

/// DA codec version of `L1Settlement`, which the DA program decodes.
pub const DA_CODEC_VERSION: u32 = 1;

/// `childProgramsCommitment` of `MetisConfig.sol`: the four words the
/// aggregation guest commits after the settlement's public values.
pub fn child_programs_commitment(p: &Programs) -> B256 {
    keccak256(
        (
            keccak256("METIS_ZIREN_CHILD_PROGRAMS_V1"),
            p.range_vkey,
            p.da_vkey,
            p.signature_vkey,
            p.config_hash,
        )
            .abi_encode_params(),
    )
}

/// Metis's `settlementProgramCommitment` of the programs verified by the
/// Ziren verifier of `verifier_hash` (its `VERIFIER_HASH`): the `program`
/// the settlement's owner approves the configuration with.
pub fn program_commitment(p: &Programs, verifier_hash: B256) -> B256 {
    keccak256(
        (
            keccak256("METIS_SETTLEMENT_PROGRAM_V1"),
            p.aggregation_vkey,
            child_programs_commitment(p),
            verifier_hash,
            keccak256("METIS_ZIREN_JOURNAL_V1"),
        )
            .abi_encode_params(),
    )
}

/// Metis's `productionProofConfigHash`: the key of
/// `L1Settlement.proofConfigs`, and `PROOF_CONFIG_HASH` of the service.
pub fn proof_config_hash(protocol_version: u32, history_version: u32, program: B256) -> B256 {
    keccak256(
        (
            keccak256("METIS_SETTLEMENT_PROFILE_CONFIG_V1"),
            protocol_version,
            DA_CODEC_VERSION,
            keccak256("METIS_DA_BLOB_KZG_V1"),
            keccak256("METIS_BLOB_ROOT_V1"),
            history_version,
            program,
            keccak256("METIS_SETTLEMENT_PUBLIC_VALUES_V2"),
        )
            .abi_encode_params(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inputs::rollup_config;
    use alloy_primitives::b256;

    const MANIFEST: &str = r#"{
        "Instance": "0x1111111111111111111111111111111111111111111111111111111111111111",
        "ChainID": 1088
    }"#;

    const AUTHORITY: &str = r#"{
        "preset": "minimal",
        "chain": {
            "chainId": 754157,
            "cancunTime": 0,
            "pragueTime": 0,
            "osakaTime": 0,
            "bpo1Time": 10,
            "amsterdamTime": 1795874074,
            "blobSchedule": {
                "cancun": {"target": 3, "max": 6, "baseFeeUpdateFraction": 3338477},
                "prague": {"target": 6, "max": 9, "baseFeeUpdateFraction": 5007716},
                "bpo3": {"target": 9, "max": 12, "baseFeeUpdateFraction": 111}
            }
        },
        "genesis": "0x5555555555555555555555555555555555555555555555555555555555555555",
        "beaconGenesis": {
            "genesis_time": "1795873690",
            "genesis_validators_root": "0x6666666666666666666666666666666666666666666666666666666666666666"
        },
        "slotSeconds": 3,
        "fuluEpoch": "0",
        "gloasEpoch": "16",
        "lightClient": {
            "Checkpoint": "0x7777777777777777777777777777777777777777777777777777777777777777",
            "ForkVersion": "0x060b81ed",
            "GloasVersion": "0x070b81ed"
        }
    }"#;

    const CONFIG_HASH: B256 =
        b256!("087cb237ebc7e7d7acd081e0d659c14c97573d9cb985f2998bbf0fc55c877c9d");

    fn programs() -> Programs {
        Programs {
            aggregation_vkey: B256::repeat_byte(0xa1),
            range_vkey: B256::repeat_byte(0xa2),
            da_vkey: B256::repeat_byte(0xa3),
            signature_vkey: B256::repeat_byte(0xa4),
            config_hash: CONFIG_HASH,
        }
    }

    /// The document of the configuration whose hash `MetisConfig.sol` and
    /// the range program pin, as the deployment script's test reads it. The
    /// Outbox domain is not part of it.
    #[test]
    fn document_of_the_vector_configuration() {
        let rollup = rollup_config(MANIFEST, AUTHORITY, 7, Some(B256::repeat_byte(0x33))).unwrap();
        assert_eq!(rollup.hash(), CONFIG_HASH);
        let expected: Value =
            serde_json::from_str(include_str!("../tests/data/proof-config.json")).unwrap();
        assert_eq!(document(&programs(), &rollup), expected);
    }

    /// The hashes of `testProofConfigHashVectors` of `MetisZirenVerifier`,
    /// computed with `cast` from the words.
    #[test]
    fn proof_config_hash_vectors() {
        let p = programs();
        assert_eq!(
            child_programs_commitment(&p),
            b256!("13c5a26d70dde19c0899dbcd2f2a1f9c3210fce654f85f9cf27ce9a96e86bcc2")
        );
        let program = program_commitment(&p, B256::repeat_byte(0xa5));
        assert_eq!(
            program,
            b256!("f96425438547bc55023a492ee631ed5e51a19631ebd2762ecd7a02186b42079a")
        );
        assert_eq!(
            proof_config_hash(3, 2, program),
            b256!("d6b4cd8b5cdcf4a9eff5aaba4538a514bec1bc5415b61eab705d9ad57d1022d3")
        );
    }
}
