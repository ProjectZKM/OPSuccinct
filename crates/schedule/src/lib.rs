//! The protocol schedule the Metis guests run under.
//!
//! Metis selects the rules of a record by its execution time: a schedule
//! gives the protocol version at Genesis and the time each later version
//! takes effect. A guest does not compile a network's schedule in. It takes
//! the schedule as an input ([`ScheduleWitness`]) and commits to it, and
//! `L1Settlement` supplies the commitment it holds for the protocol version
//! of the settlement (`scheduleCommitments[version]`), so a proof under
//! another schedule does not settle.
//!
//! The witness is the prefix of the schedule through the version of the
//! proof. Metis rejects a record whose execution time is outside that
//! version, which is why a settlement does not span a protocol upgrade.
use alloy_primitives::B256;
use anyhow::Result;
use metis_protocol::{
    ProtocolUpgrade, ProtocolVersion, ReplaySchedule, Schedule, proof_artifact::schedule_commitment,
};
use serde::{Deserialize, Serialize};

/// The initial protocol version and the activations through the version of
/// the proof.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleWitness {
    /// Protocol version at Genesis.
    pub initial: u32,
    /// Activation time and version of every upgrade, in order. The last is
    /// the version of the proof; with none it is `initial`.
    pub upgrades: Vec<(u64, u32)>,
}

/// A [`ScheduleWitness`] as Metis reads it.
pub struct OpenedSchedule {
    plan: Schedule,
    /// The protocol version of the proof.
    pub version: ProtocolVersion,
    /// Metis `schedule_commitment` of the prefix, the `scheduleCommitment` of
    /// the settlement.
    pub commitment: B256,
}

impl ScheduleWitness {
    /// Check the order of the upgrades and commit to the prefix.
    pub fn open(&self) -> Result<OpenedSchedule> {
        let upgrades = self
            .upgrades
            .iter()
            .map(|&(timestamp, version)| ProtocolUpgrade {
                timestamp,
                version: ProtocolVersion(version),
            })
            .collect();

        // Genesis time zero: every activation is after it.
        let plan = Schedule::new(ProtocolVersion(self.initial), 0, upgrades)?;
        let version = plan.version_at(u64::MAX);
        let commitment = schedule_commitment(&plan, version)?;
        Ok(OpenedSchedule {
            plan,
            version,
            commitment,
        })
    }
}

impl OpenedSchedule {
    /// The rules of `network` under this schedule. A record outside the
    /// version of the proof is rejected.
    pub fn replay(&self, network: B256) -> Result<ReplaySchedule<'_>> {
        ReplaySchedule::from_witness(network, self.version, self.commitment, &self.plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commits_to_the_prefix() {
        let initial = ScheduleWitness {
            initial: 1,
            upgrades: vec![],
        };
        let opened = initial.open().unwrap();
        assert_eq!(opened.version, ProtocolVersion(1));
        opened.replay(B256::repeat_byte(1)).unwrap();

        let upgraded = ScheduleWitness {
            initial: 1,
            upgrades: vec![(1000, 2)],
        };
        let next = upgraded.open().unwrap();
        assert_eq!(next.version, ProtocolVersion(2));
        assert_ne!(next.commitment, opened.commitment);

        // Upgrades are in order of time and version.
        let unordered = ScheduleWitness {
            initial: 1,
            upgrades: vec![(1000, 2), (1000, 3)],
        };
        assert!(unordered.open().is_err());
    }

    /// The commitments `L1Settlement` holds per protocol version for a
    /// schedule of two upgrades (Metis
    /// `spec/testvectors/da/settlement-config.json`).
    #[test]
    fn commitments_are_the_settlements() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../da/tests/data/settlement-config.json"))
                .unwrap();
        let number = |v: &serde_json::Value| v.as_u64().unwrap();
        let initial = number(&v["initialProtocolVersion"]) as u32;
        let upgrades: Vec<(u64, u32)> = v["upgradeTimestamps"]
            .as_array()
            .unwrap()
            .iter()
            .zip(v["upgradeVersions"].as_array().unwrap())
            .map(|(time, version)| (number(time), number(version) as u32))
            .collect();
        let prefixes = v["prefixes"].as_array().unwrap();
        assert_eq!(prefixes.len(), upgrades.len() + 1);

        for (count, prefix) in prefixes.iter().enumerate() {
            let opened = ScheduleWitness {
                initial,
                upgrades: upgrades[..count].to_vec(),
            }
            .open()
            .unwrap();
            assert_eq!(
                u64::from(opened.version.0),
                number(&prefix["protocolVersion"])
            );
            let expected: B256 = prefix["scheduleCommitment"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(opened.commitment, expected);
        }
    }
}
