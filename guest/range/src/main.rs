//! Metis range guest: replay consecutive heights of one Batch (see `metis_range`).
//!
//! Input (`ZKMStdin`): `write(&RangeInput)`.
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
    // The records stay in the input: `RangeInput` borrows them.
    let input = zkm_zkvm::io::read_vec();
    let input: RangeInput = bincode::deserialize(&input).expect("range input");
    let output = replay(&input).expect("range replay failed");
    zkm_zkvm::io::commit_slice(&output.public_values.abi_encode());
}
