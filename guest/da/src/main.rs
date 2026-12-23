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

/// `alloy_primitives::keccak256` with the `native-keccak` feature calls this;
/// it runs on Ziren's keccak sponge precompile.
///
/// # Safety
///
/// `bytes` must be valid for `len` bytes and `output` for 32 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn native_keccak256(bytes: *const u8, len: usize, output: *mut u8) {
    let input = unsafe { core::slice::from_raw_parts(bytes, len) };
    let digest = zkm_zkvm::lib::keccak256::keccak256(input);
    unsafe { core::ptr::copy_nonoverlapping(digest.as_ptr(), output, 32) };
}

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
