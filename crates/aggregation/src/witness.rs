//! Host side: the parts of a [`HistoryWitness`](crate::HistoryWitness) from
//! what Ethereum nodes serve, the execution JSON-RPC and the Beacon REST API.
use crate::history::{BeaconHeader, Checkpoint, PARENT_HASH_GINDEX, branch_root};
use alloy_primitives::{B256, U256, hex, keccak256};
use alloy_rlp::Encodable;
use alloy_sol_types::SolValue;
use anyhow::{Context, Result, ensure};
use serde_json::Value;

fn text<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name].as_str().with_context(|| format!("missing {name}"))
}

fn bytes(v: &Value, name: &str) -> Result<Vec<u8>> {
    let encoded = text(v, name)?;
    hex::decode(encoded.strip_prefix("0x").context("hex prefix")?)
        .with_context(|| format!("bad {name}"))
}

fn fixed<const N: usize>(v: &Value, name: &str) -> Result<[u8; N]> {
    bytes(v, name)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("wrong {name} length"))
}

fn decimal(v: &Value, name: &str) -> Result<u64> {
    text(v, name)?
        .parse()
        .with_context(|| format!("bad {name}"))
}

/// The RLP of an execution header from its JSON-RPC form
/// (`eth_getBlockByHash`), of Amsterdam. It must hash to the header's `hash`.
pub fn execution_header_rlp(header: &Value) -> Result<Vec<u8>> {
    // Field and byte width; 0 for a quantity, `None` for any length.
    let fields = [
        ("parentHash", Some(32)),
        ("sha3Uncles", Some(32)),
        ("miner", Some(20)),
        ("stateRoot", Some(32)),
        ("transactionsRoot", Some(32)),
        ("receiptsRoot", Some(32)),
        ("logsBloom", Some(256)),
        ("difficulty", Some(0)),
        ("number", Some(0)),
        ("gasLimit", Some(0)),
        ("gasUsed", Some(0)),
        ("timestamp", Some(0)),
        ("extraData", None),
        ("mixHash", Some(32)),
        ("nonce", Some(8)),
        ("baseFeePerGas", Some(0)),
        ("withdrawalsRoot", Some(32)),
        ("blobGasUsed", Some(0)),
        ("excessBlobGas", Some(0)),
        ("parentBeaconBlockRoot", Some(32)),
        ("requestsHash", Some(32)),
        ("blockAccessListHash", Some(32)),
        ("slotNumber", Some(0)),
    ];
    let mut payload = Vec::new();
    for (name, width) in fields {
        let value = match width {
            Some(0) => {
                let digits = text(header, name)?
                    .strip_prefix("0x")
                    .context("quantity prefix")?;
                let n = U256::from_str_radix(digits, 16).with_context(|| format!("bad {name}"))?;
                n.to_be_bytes_trimmed_vec()
            }
            _ => {
                let value = bytes(header, name)?;
                ensure!(
                    width.is_none_or(|w| value.len() == w),
                    "wrong {name} length"
                );
                value
            }
        };
        value.as_slice().encode(&mut payload);
    }

    let mut out = Vec::with_capacity(payload.len() + 3);
    alloy_rlp::Header {
        list: true,
        payload_length: payload.len(),
    }
    .encode(&mut out);
    out.extend_from_slice(&payload);
    ensure!(
        keccak256(&out).0 == fixed::<32>(header, "hash")?,
        "header fields do not hash to its hash"
    );
    Ok(out)
}

/// A `BeaconBlockHeader` from its Beacon API JSON form.
pub fn beacon_header(header: &Value) -> Result<BeaconHeader> {
    Ok(BeaconHeader {
        slot: decimal(header, "slot")?,
        proposer_index: decimal(header, "proposer_index")?,
        parent_root: fixed(header, "parent_root")?,
        state_root: fixed(header, "state_root")?,
        body_root: fixed(header, "body_root")?,
    })
}

fn nodes(branch: &Value) -> Result<Vec<[u8; 32]>> {
    branch
        .as_array()
        .context("missing execution_branch")?
        .iter()
        .map(|node| {
            let node = node.as_str().context("branch node")?;
            let node = hex::decode(node.strip_prefix("0x").context("hex prefix")?)?;
            <[u8; 32]>::try_from(node).map_err(|_| anyhow::anyhow!("branch node length"))
        })
        .collect()
}

/// The [`Checkpoint`] of a finalized block from its light-client header, as
/// the Beacon API serves it in a bootstrap or a finality update, and the
/// registry's identity.
///
/// The header holds `beacon`, `execution_block_hash` and the
/// `execution_branch` from that hash to the block body.
pub fn checkpoint(
    light_header: &Value,
    network: B256,
    instance: B256,
    version: u32,
    epoch: u64,
) -> Result<Checkpoint> {
    ensure!(
        light_header["execution"].is_null(),
        "payload header in a Gloas block"
    );
    Ok(Checkpoint {
        network: network.0,
        instance: instance.0,
        version,
        epoch,
        header: beacon_header(&light_header["beacon"])?,
        execution: fixed(light_header, "execution_block_hash")?,
        execution_branch: nodes(&light_header["execution_branch"])?,
    })
}

/// A made-up L1 for tests and cycle measurements. It starts with an
/// execution block, and every slot from 0 has a Beacon block that holds a bid
/// on a new execution block. A slot can withhold its payload: it then has a
/// Beacon block and no execution block, and the next bid builds on the same
/// parent.
pub struct SyntheticL1 {
    beacons: Vec<BeaconHeader>,
    headers: Vec<Vec<u8>>,
    /// Per slot, the index of the execution block its bid builds on.
    parents: Vec<usize>,
}

impl SyntheticL1 {
    /// Siblings of the parent block hash in the body of slot `slot`.
    fn siblings(slot: u64) -> Vec<[u8; 32]> {
        (0..PARENT_HASH_GINDEX.ilog2())
            .map(|depth| keccak256((slot, depth as u64).abi_encode()).0)
            .collect()
    }

    /// An L1 of `slots` slots, each with its payload.
    pub fn new(slots: u64) -> Self {
        Self::with_withheld(slots, &[])
    }

    /// The same, where the slots `withheld` reveal no payload.
    pub fn with_withheld(slots: u64, withheld: &[u64]) -> Self {
        Self::with_state(slots, withheld, B256::ZERO)
    }

    /// The same, where every execution block has the state root `state`.
    pub fn with_state(slots: u64, withheld: &[u64], state: B256) -> Self {
        let mut l1 = Self {
            beacons: Vec::new(),
            headers: Vec::new(),
            parents: Vec::new(),
        };
        let mut parent_beacon = B256::ZERO;
        l1.push_execution(0, state);
        for slot in 0..slots {
            l1.parents.push(l1.headers.len() - 1);
            l1.push_beacon(slot, &mut parent_beacon);
            if !withheld.contains(&slot) {
                l1.push_execution(slot + 1, state);
            }
        }

        l1
    }

    /// Append an execution block on the last one: a 23-field header as long
    /// as a real one, with only the parent hash, the state root and the
    /// number filled in.
    fn push_execution(&mut self, number: u64, state: B256) {
        let parent = self.headers.last().map_or(B256::ZERO, keccak256);
        let mut payload = Vec::new();
        for field in 0..23 {
            match field {
                0 => parent.as_slice().encode(&mut payload),
                2 => [0u8; 20].as_slice().encode(&mut payload),
                3 => state.as_slice().encode(&mut payload),
                6 => [0u8; 256].as_slice().encode(&mut payload),
                8 => U256::from(number)
                    .to_be_bytes_trimmed_vec()
                    .as_slice()
                    .encode(&mut payload),
                14 => [0u8; 8].as_slice().encode(&mut payload),
                1 | 4 | 5 | 13 | 16 | 19 | 20 | 21 => [0u8; 32].as_slice().encode(&mut payload),
                _ => [0u8; 0].as_slice().encode(&mut payload),
            }
        }
        let mut header = Vec::new();
        alloy_rlp::Header {
            list: true,
            payload_length: payload.len(),
        }
        .encode(&mut header);
        header.extend_from_slice(&payload);
        self.headers.push(header);
    }

    /// Append the Beacon block of `slot` on `parent`, and move `parent` to it.
    fn push_beacon(&mut self, slot: u64, parent: &mut B256) {
        let proven = keccak256(&self.headers[self.parents[slot as usize]]);
        let beacon = BeaconHeader {
            slot,
            proposer_index: slot % 7,
            parent_root: parent.0,
            state_root: keccak256(("state", slot).abi_encode()).0,
            body_root: branch_root(proven.0, &Self::siblings(slot), PARENT_HASH_GINDEX)
                .expect("full branch"),
        };
        *parent = beacon.root();
        self.beacons.push(beacon);
    }

    /// The fact of the Beacon block at `slot`.
    pub fn fact(&self, slot: u64) -> crate::Fact {
        crate::Fact {
            slot,
            beacon: self.beacons[slot as usize].root(),
            execution: keccak256(&self.headers[self.parents[slot as usize]]),
        }
    }

    /// The witness authenticating the facts of `slots`, ascending, under the
    /// block at `checkpoint` as the finalized checkpoint.
    pub fn witness(&self, checkpoint: u64, slots: &[u64]) -> crate::HistoryWitness {
        let oldest = slots.first().copied().unwrap_or(checkpoint);
        let top = self.parents[checkpoint as usize];
        let bottom = self.parents[oldest as usize];
        crate::HistoryWitness {
            checkpoint: Checkpoint {
                network: [0x41; 32],
                instance: [0x42; 32],
                version: 1,
                epoch: checkpoint / 32,
                header: self.beacons[checkpoint as usize].clone(),
                execution: keccak256(&self.headers[top]).0,
                execution_branch: Self::siblings(checkpoint),
            },
            headers: (bottom..=top)
                .rev()
                .map(|n| self.headers[n].clone())
                .collect(),
            ancestors: (oldest..checkpoint)
                .rev()
                .map(|slot| self.beacons[slot as usize].clone())
                .collect(),
        }
    }
}
