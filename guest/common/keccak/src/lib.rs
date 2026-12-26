//! The Keccak-256 hooks that `alloy-primitives` (`native-keccak`) and Metis
//! (`native-keccak-parts`) leave to the program, on Ziren's sponge precompile.

/// The rate of Keccak-256 in words, and with the two zero words that the
/// precompile reads after it.
const RATE: usize = 34;
const STRIDE: usize = RATE + 2;

/// # Safety
///
/// `bytes` must be valid for `len` bytes and `output` for 32 bytes.
#[cfg(target_os = "zkvm")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn native_keccak256(bytes: *const u8, len: usize, output: *mut u8) {
    let input = unsafe { core::slice::from_raw_parts(bytes, len) };
    let digest = zkm_zkvm::lib::keccak256::keccak256(input);
    unsafe { core::ptr::copy_nonoverlapping(digest.as_ptr(), output, 32) };
}

/// # Safety
///
/// `parts` must hold `count` parts, each valid for reading, and `output` must be
/// valid for 32 bytes.
#[cfg(target_os = "zkvm")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn native_keccak256_parts(
    parts: *const metis_native_state::KeccakPart,
    count: usize,
    output: *mut u8,
) {
    let parts: Vec<&[u8]> = unsafe { core::slice::from_raw_parts(parts, count) }
        .iter()
        .map(|part| unsafe { core::slice::from_raw_parts(part.data, part.len) })
        .collect();
    let words = sponge_words(&parts);
    // The precompile takes the length in word 16 and leaves the digest in the
    // first eight.
    let mut state = [0u32; 17];
    state[16] = words.len() as u32;
    unsafe {
        zkm_zkvm::lib::syscall_keccak_sponge(words.as_ptr(), &mut state);
        core::ptr::copy_nonoverlapping(state.as_ptr().cast::<u8>(), output, 32);
    }
}

/// The padded input of the precompile for the concatenation of `parts`: the
/// layout of `zkm_lib::keccak256::keccak_sponge_words`, each part copied once
/// and by words, whatever its alignment.
pub fn sponge_words(parts: &[&[u8]]) -> Vec<u32> {
    let len: usize = parts.iter().map(|part| part.len()).sum();
    let total = (len / (4 * RATE) + 1) * STRIDE;
    let mut words = Vec::with_capacity(total);
    // Words the current block still takes, and the bytes of an unfinished one.
    let mut room = RATE;
    let (mut partial, mut bits) = (0u32, 0);

    for mut part in parts.iter().copied() {
        while bits != 0 {
            let Some((&byte, rest)) = part.split_first() else {
                break;
            };
            part = rest;
            partial |= u32::from(byte) << bits;
            bits += 8;
            if bits == 32 {
                words.push(partial);
                (partial, bits) = (0, 0);
                room -= 1;
                if room == 0 {
                    words.extend_from_slice(&[0, 0]);
                    room = RATE;
                }
            }
        }
        while part.len() >= 4 {
            if room == RATE && part.len() >= 4 * RATE {
                part = extend_blocks(&mut words, part);
                continue;
            }
            let count = room.min(part.len() / 4);
            let (now, rest) = part.split_at(4 * count);
            words.extend(
                now.chunks_exact(4)
                    .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])),
            );
            part = rest;
            room -= count;
            if room == 0 {
                words.extend_from_slice(&[0, 0]);
                room = RATE;
            }
        }
        for &byte in part {
            partial |= u32::from(byte) << bits;
            bits += 8;
        }
    }

    // Keccak's `10*1`: the first bit after the input and the last of the block.
    partial |= 1 << bits;
    for _ in 1..room {
        words.push(partial);
        partial = 0;
    }
    words.extend_from_slice(&[partial | 0x8000_0000, 0, 0]);
    debug_assert_eq!(words.len(), total);
    words
}

/// Appends the whole blocks at the front of `bytes`, each with its two zero
/// words, and returns the rest. Nearly all of a large input goes through here.
fn extend_blocks<'a>(words: &mut Vec<u32>, bytes: &'a [u8]) -> &'a [u8] {
    let blocks = bytes.len() / (4 * RATE);
    words.reserve(blocks * STRIDE);
    let at = words.len();
    let from = bytes.as_ptr().cast::<u32>();
    // SAFETY: `RATE` words of every block are readable, and `STRIDE` words
    // reserved for it; all of them are written before the length covers them.
    unsafe {
        let to = words.as_mut_ptr().add(at);
        if from.is_aligned() {
            copy_blocks(from, to, blocks, |p| unsafe { p.read() });
        } else {
            copy_blocks(from, to, blocks, |p| unsafe { p.read_unaligned() });
        }
        words.set_len(at + blocks * STRIDE);
    }
    &bytes[blocks * 4 * RATE..]
}

/// # Safety
///
/// `RATE` words of every block must be readable at `from` with `read`, and
/// `STRIDE` words writable at `to`.
#[inline(always)]
unsafe fn copy_blocks(
    mut from: *const u32,
    mut to: *mut u32,
    blocks: usize,
    read: impl Fn(*const u32) -> u32,
) {
    macro_rules! words {
        ($($i:literal)*) => { $( to.add($i).write(read(from.add($i))); )* };
    }
    unsafe {
        let end = to.add(blocks * STRIDE);
        while to != end {
            words!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16);
            words!(17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33);
            to.add(RATE).write(0);
            to.add(RATE + 1).write(0);
            from = from.add(RATE);
            to = to.add(STRIDE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sponge_words;
    use zkm_lib::keccak256::keccak_sponge_words;

    #[test]
    fn the_layout_is_that_of_the_whole_input() {
        let data: Vec<u8> = (0..3_000u32)
            .map(|i| (i.wrapping_mul(0x9e37_79b9) >> 13) as u8)
            .collect();
        let mut cut = 0usize;
        for offset in 0..4 {
            for len in (0..700).chain([1_359, 1_360, 1_361, 2_900]) {
                let input = &data[offset..offset + len];
                let expected = keccak_sponge_words(input);
                assert_eq!(sponge_words(&[input]), expected, "{offset} {len}");
                for _ in 0..6 {
                    cut = cut.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(12_345);
                    let a = (cut >> 20) % (len + 1);
                    let b = a + (cut >> 40) % (len - a + 1);
                    let parts = [&input[..a], &input[a..b], &[], &input[b..]];
                    assert_eq!(sponge_words(&parts), expected, "{offset} {len} {a} {b}");
                }
            }
        }
        assert_eq!(sponge_words(&[]), keccak_sponge_words(&[]));
    }
}
