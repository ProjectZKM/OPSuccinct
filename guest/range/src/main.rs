//! Metis range guest: replay consecutive heights of one Batch (see `metis_range`).
//!
//! Input (`ZKMStdin`): `write(&RangeInput)`, then one `write_vec(record)` per
//! height.
//!
//! Output: `abi.encode(RangePublicValues)`.
#![no_main]
zkm_zkvm::entrypoint!(main);

use alloy_sol_types::SolValue;
use metis_range::{RangeInput, replay};

// `alloy_primitives::keccak256` and `metis_protocol::keccak256_parts` call its
// hooks; they run on Ziren's keccak sponge precompile.
use metis_guest_keccak as _;

pub fn main() {
    let mut input = zkm_zkvm::io::read::<RangeInput>();
    for height in &mut input.heights {
        height.record = zkm_zkvm::io::read_vec();
    }
    let output = replay(&input).expect("range replay failed");
    zkm_zkvm::io::commit_slice(&output.public_values.abi_encode());
}
