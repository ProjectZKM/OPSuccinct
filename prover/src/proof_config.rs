//! The proof configuration as the document Metis's `SetProofConfig` script
//! reads: the program keys and rollup configuration hash of a `ProofConfig`,
//! which names no verifier, and the rollup configuration that hash is of,
//! field by field as `RollupConfig` and `L1Authority` of
//! `SettlementRange.sol`.
//!
//! Integers are decimal strings, since an epoch can be `u64::MAX`. An absent
//! value is zero with its flag false, as it is hashed.
use crate::db::Commitments;
use alloy_primitives::hex;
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
pub fn document(c: &Commitments, r: &RollupConfig) -> Value {
    let successor = r.outbox.and_then(|o| o.successor);
    json!({
        "proofConfig": {
            "aggregationVkey": c.aggregation_vkey,
            "rangeVkeyCommitment": c.range_vkey,
            "daVkeyCommitment": c.da_vkey,
            "signatureVkeyCommitment": c.signature_vkey,
            "rollupConfigHash": c.rollup_config_hash,
        },
        "rollupConfig": {
            "instance": r.instance,
            "chainId": r.chain_id.to_string(),
            "executionProfile": r.execution_profile,
            "hubUpgrades": [r.upgrades[0].to_string(), r.upgrades[1].to_string()],
            "executionGenesis": r.execution_genesis.to_string(),
            "hasOutbox": r.outbox.is_some(),
            "outboxInitial": r.outbox.map(|o| o.initial).unwrap_or_default(),
            "hasSuccessor": successor.is_some(),
            "successorActivationE": successor.map(|s| s.0).unwrap_or_default().to_string(),
            "successorDomain": successor.map(|s| s.1).unwrap_or_default(),
            "authority": authority(&r.authority),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inputs::rollup_config;
    use alloy_primitives::{B256, b256};
    use metis_range::Schedule;

    const MANIFEST: &str = r#"{
        "Instance": "0x1111111111111111111111111111111111111111111111111111111111111111",
        "ChainID": 1088,
        "ExecutionProfileID": "0x2222222222222222222222222222222222222222222222222222222222222222",
        "HubUpgrades": [5, 9]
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

    /// The document of the configuration whose hash `SettlementRange.sol`
    /// and the range program pin, as Metis's `SetProofConfig` test reads it.
    #[test]
    fn document_of_the_vector_configuration() {
        let rollup = rollup_config(
            MANIFEST,
            AUTHORITY,
            7,
            Some(Schedule {
                initial: B256::repeat_byte(0x33),
                successor: Some((20, B256::repeat_byte(0x44))),
            }),
        )
        .unwrap();
        let hash = b256!("f2607cd802b99cfe51f6a44954709f0ad32c48c9f141f70b2636692f12931f6c");
        assert_eq!(rollup.hash(), hash);
        let commitments = Commitments {
            da_vkey: B256::repeat_byte(0xa3),
            signature_vkey: B256::repeat_byte(0xa4),
            range_vkey: B256::repeat_byte(0xa2),
            aggregation_vkey: B256::repeat_byte(0xa1),
            rollup_config_hash: hash,
        };
        let expected: Value =
            serde_json::from_str(include_str!("../tests/data/proof-config.json")).unwrap();
        assert_eq!(document(&commitments, &rollup), expected);
    }
}
