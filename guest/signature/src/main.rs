//! Metis signature guest: the signatures of one Batch (see `metis_signature`).
//!
//! Input (`ZKMStdin`): `write(&SignatureInput)`.
//!
//! Output: the 184 bytes of the Batch (`metis_signature::JOURNAL_BYTES`),
//! committed raw.
#![no_main]
zkm_zkvm::entrypoint!(main);

use metis_signature::{SignatureInput, verify};

// `alloy_primitives::keccak256` and `metis_protocol::keccak256_parts` call its
// hooks; they run on Ziren's keccak sponge precompile.
use metis_guest_keccak as _;

pub fn main() {
    let input = zkm_zkvm::io::read::<SignatureInput>();
    let journal = verify(&input).expect("signature verification failed");
    zkm_zkvm::io::commit_slice(&journal);
}
