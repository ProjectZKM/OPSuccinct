//! The part of `keccak-hash` 0.11.0 that `eth_trie` uses. Upstream hashes with
//! `tiny-keccak`, in software; here `alloy_primitives::keccak256` does, which a
//! guest runs on Ziren's precompile.
#![no_std]

pub use primitive_types::H256;

/// The Keccak-256 of the RLP encoding of empty data.
pub const KECCAK_NULL_RLP: H256 = H256([
    0x56, 0xe8, 0x1f, 0x17, 0x1b, 0xcc, 0x55, 0xa6, 0xff, 0x83, 0x45, 0xe6, 0x92, 0xc0, 0xf8, 0x6e,
    0x5b, 0x48, 0xe0, 0x1b, 0x99, 0x6c, 0xad, 0xc0, 0x01, 0x62, 0x2f, 0xb5, 0xe3, 0x63, 0xb4, 0x21,
]);

pub fn keccak<T: AsRef<[u8]>>(s: T) -> H256 {
    H256(alloy_primitives::keccak256(s).0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_null_root_is_the_hash_of_empty_data() {
        assert_eq!(super::keccak([0x80]), super::KECCAK_NULL_RLP);
    }
}
