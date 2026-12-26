//! Metis DA guest: one proof per Batch (see `metis_da`).
//!
//! Input, in order (`ZKMStdin`):
//! 1. `write(&schedule: ScheduleWitness)`: the protocol schedule of
//!    `L1Settlement` through the version the Batch is decoded under
//! 2. `write_vec(abi.encode(BatchManifest))`
//! 3. `write_vec(blob_hashes)`: the versioned hash of every blob, 32 bytes
//!    each, in Batch order
//! 4. `write_vec(blobs)`: every blob, 131072 bytes each, in the same order
//! 5. `write_vec(kzg)`: per blob, its 48-byte KZG commitment and the 48-byte
//!    proof of its evaluation at the blob's challenge
//!
//! The byte vectors are read raw rather than through serde, since the blobs
//! of a Batch can reach 16 MiB.
//!
//! Output: `abi.encode(DaPublicValues)`.
#![no_main]
zkm_zkvm::entrypoint!(main);

use metis_da::{DaInput, ScheduleWitness, verify};

// `alloy_primitives::keccak256` and `metis_protocol::keccak256_parts` call its
// hooks; they run on Ziren's keccak sponge precompile.
use metis_guest_keccak as _;

pub fn main() {
    let schedule = zkm_zkvm::io::read::<ScheduleWitness>();
    let manifest = zkm_zkvm::io::read_vec();
    let blob_hashes = zkm_zkvm::io::read_vec();
    let blobs = zkm_zkvm::io::read_vec();
    let kzg = zkm_zkvm::io::read_vec();
    let input = DaInput {
        schedule,
        manifest,
        blob_hashes,
        blobs,
        kzg,
    };
    let public = verify(&input).expect("DA verification failed");
    zkm_zkvm::io::commit_slice(&public.encode());
}
