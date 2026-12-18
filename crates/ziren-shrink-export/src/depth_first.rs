//! The depth-first packet: one Merkle multiproof per WHIR oracle.
//!
//! A raw packet carries every query's whole Merkle path, so a node that the
//! paths of several queries share is sent once for each. The depth-first
//! packet sends it once. It keeps the raw header with mode byte 4, every
//! field and every hash outside the paths, in their order. Then come, for
//! every queried oracle, the sorted order of its queries, two bytes each (the
//! query's number, and the level where its path meets the next one's, `0xff`
//! for an index sampled twice), zero padded to whole words, and after them
//! the siblings in the order the verifier's walk reads them.
//!
//! This is a change of representation. Every hash keeps its 256 bits and the
//! verifier recomputes every root; the nodes left out are the ones it
//! computes itself from the leaves and the siblings it has read.
//!
//! The query indices are the verifier's own
//! (`zkm_pcs::whir::export::with_query_indices`). A packet written from other
//! indices is refused on chain: the walk checks the order against the indices
//! it samples.

use crate::wire::{ensure, LeafRange, Result, WireError, HEADER, MODE_AT};

/// Mode byte of a depth-first packet. It is a mode of the generated
/// verifier's entry, which the modes of [`crate::wire::Mode`] are not.
pub const MODE: u8 = 4;
/// Level of a query whose index the next query repeats.
const REPEATED: u8 = 0xff;

/// The sorted order of one oracle's queries: each with the level where its
/// path meets the next one's, the tree's height for the last.
fn hints(indices: &[usize], height: usize) -> Vec<(usize, u8)> {
    let mut order: Vec<usize> = (0..indices.len()).collect();
    order.sort_by_key(|&q| (indices[q], q));
    order
        .iter()
        .enumerate()
        .map(|(i, &q)| match order.get(i + 1) {
            None => (q, height as u8),
            Some(&next) if indices[next] == indices[q] => (q, REPEATED),
            Some(&next) => (q, (indices[next] ^ indices[q]).ilog2() as u8),
        })
        .collect()
}

/// The `(query, level)` siblings the verifier's walk reads, in its order.
///
/// The walk goes through the queries in sorted order and climbs each to the
/// level where the next one joins. Below that level it reads a sibling,
/// unless the sibling is the subtree it has just finished, which it kept.
fn siblings_read(hint: &[(usize, u8)]) -> Vec<(usize, usize)> {
    let mut finished: Vec<usize> = Vec::new();
    let mut read = Vec::new();
    for &(query, top) in hint {
        if top == REPEATED {
            continue;
        }
        for level in 0..top as usize {
            if finished.last() == Some(&level) {
                finished.pop();
            } else {
                read.push((query, level));
            }
        }
        finished.push(top as usize);
    }
    read
}

/// The depth-first packet of the raw packet `raw`, whose leaves are `leaves`
/// in the packet's order and whose oracles were queried at `indices`, one
/// list per oracle in the proof's order. The first oracle's queries open
/// every committed root, a leaf per root.
pub fn encode(
    raw: &[u8],
    field_count: usize,
    hash_count: usize,
    leaves: &[LeafRange],
    indices: &[Vec<usize>],
) -> Result<Vec<u8>> {
    let hashes_at = HEADER + 4 * field_count;
    ensure(
        raw.len() == hashes_at + 32 * hash_count && raw[MODE_AT] == 0,
        "not a raw packet of this profile",
    )?;
    ensure(
        !indices.is_empty(),
        "no query indices: the verification noted none",
    )?;
    // A query's number is one byte of the stream.
    ensure(
        indices.iter().all(|list| (1..=256).contains(&list.len())),
        "every oracle needs 1..=256 query indices",
    )?;
    let later: usize = indices[1..].iter().map(Vec::len).sum();
    let first_leaves = leaves
        .len()
        .checked_sub(later)
        .ok_or(WireError("fewer leaves than queries"))?;
    ensure(
        first_leaves != 0 && first_leaves % indices[0].len() == 0,
        "the first oracle's leaves are not a whole number for each query",
    )?;
    let roots = first_leaves / indices[0].len();

    // The paths are one region of the hash slots.
    let path_first = leaves.first().map_or(0, |leaf| leaf.path_start);
    let mut path_end = path_first;
    for leaf in leaves {
        ensure(leaf.path_start == path_end, "path slots are not one region")?;
        path_end += leaf.path_len;
    }
    ensure(path_end <= hash_count, "path slots exceed the packet")?;
    let slot = |index: usize| &raw[hashes_at + 32 * index..hashes_at + 32 * (index + 1)];

    let mut hint_bytes: Vec<u8> = Vec::new();
    let mut siblings: Vec<u8> = Vec::new();
    let mut next_leaf = 0;
    for (round, list) in indices.iter().enumerate() {
        let trees = if round == 0 { roots } else { 1 };
        let group = &leaves[next_leaf..next_leaf + trees * list.len()];
        next_leaf += group.len();
        let height = group[0].path_len;
        ensure(
            height < REPEATED as usize && group.iter().all(|leaf| leaf.path_len == height),
            "the leaves of one oracle have paths of different heights",
        )?;
        ensure(
            list.iter().all(|&index| index >> height == 0),
            "a query index exceeds its oracle",
        )?;
        let hint = hints(list, height);
        for &(query, level) in &hint {
            hint_bytes.extend([query as u8, level]);
        }
        let read = siblings_read(&hint);
        for tree in 0..trees {
            for &(query, level) in &read {
                siblings.extend(slot(group[query * trees + tree].path_start + level));
            }
        }
    }
    hint_bytes.resize(hint_bytes.len().div_ceil(32) * 32, 0);
    // The verifier puts the stream into the path region behind its word count.
    ensure(
        (hint_bytes.len() + siblings.len()) / 32 < path_end - path_first,
        "the depth-first stream does not fit the path region",
    )?;

    let mut packet = raw[..hashes_at].to_vec();
    packet[MODE_AT] = MODE;
    packet.extend(&raw[hashes_at..hashes_at + 32 * path_first]);
    packet.extend(&raw[hashes_at + 32 * path_end..]);
    packet.extend(hint_bytes);
    packet.extend(siblings);
    Ok(packet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p3_keccak::Keccak256Hash;
    use p3_symmetric::CryptographicHasher;

    type Digest = [u8; 32];

    /// The leaf at `index` of the test's tree number `tree`.
    fn leaf(tree: usize, index: usize) -> Digest {
        Keccak256Hash.hash_iter([tree as u8, index as u8, (index >> 8) as u8])
    }

    fn pair(left: &Digest, right: &Digest) -> Digest {
        Keccak256Hash.hash_iter(left.iter().chain(right).copied())
    }

    /// Every level of the tree over `leaves`, the leaves first.
    fn tree(leaves: Vec<Digest>) -> Vec<Vec<Digest>> {
        let mut levels = vec![leaves];
        while levels.last().unwrap().len() > 1 {
            let below = levels.last().unwrap();
            levels.push(below.chunks(2).map(|c| pair(&c[0], &c[1])).collect());
        }
        levels
    }

    /// The verifier's walk: the root it computes from the leaves and the
    /// stream, and how many siblings it read.
    fn walk(
        hint: &[(usize, u8)],
        indices: &[usize],
        leaf: impl Fn(usize) -> Digest,
        stream: &[Digest],
        height: usize,
    ) -> (Digest, usize) {
        let mut stack: Vec<(Digest, usize)> = Vec::new();
        let mut at = 0;
        let mut seen = vec![false; indices.len()];
        for (i, &(query, top)) in hint.iter().enumerate() {
            assert!(!core::mem::replace(&mut seen[query], true));
            let mut node = indices[query];
            let mut current = leaf(query);
            match hint.get(i + 1) {
                None => assert_eq!(top as usize, height),
                Some(&(next, _)) if top == REPEATED => {
                    assert!(indices[next] == node && next > query && leaf(next) == current);
                    continue;
                }
                Some(&(next, _)) => {
                    assert!((indices[next] ^ node) >> top == 1 && indices[next] > node)
                }
            }
            for level in 0..top as usize {
                if stack.last().is_some_and(|&(_, l)| l == level) {
                    current = pair(&stack.pop().unwrap().0, &current);
                } else {
                    let sibling = stream[at];
                    at += 1;
                    current = if node & 1 == 1 {
                        pair(&sibling, &current)
                    } else {
                        pair(&current, &sibling)
                    };
                }
                node >>= 1;
            }
            stack.push((current, top as usize));
        }
        assert!(seen.iter().all(|&s| s) && stack.len() == 1);
        (stack[0].0, at)
    }

    /// A raw packet of two oracles, the first under two roots, with the
    /// queries at `indices`; and the three roots.
    fn fixture(
        indices: &[Vec<usize>; 2],
        heights: [usize; 2],
    ) -> (Vec<u8>, Vec<LeafRange>, Vec<Digest>) {
        let trees: Vec<Vec<Vec<Digest>>> = [(0, heights[0]), (1, heights[0]), (2, heights[1])]
            .into_iter()
            .map(|(t, height)| tree((0..1 << height).map(|i| leaf(t, i)).collect()))
            .collect();
        // Hash slots: one before the paths, the paths, one after.
        let mut hashes: Vec<Digest> = vec![[7; 32]];
        let mut leaves = Vec::new();
        let mut path = |hashes: &mut Vec<Digest>, t: usize, index: usize, height: usize| {
            leaves.push(LeafRange {
                field_start: 0,
                field_count: 0,
                path_start: hashes.len(),
                path_len: height,
            });
            for level in 0..height {
                hashes.push(trees[t][level][(index >> level) ^ 1]);
            }
        };
        for &index in &indices[0] {
            path(&mut hashes, 0, index, heights[0]);
            path(&mut hashes, 1, index, heights[0]);
        }
        for &index in &indices[1] {
            path(&mut hashes, 2, index, heights[1]);
        }
        hashes.push([9; 32]);
        let mut raw = vec![0; HEADER];
        raw.extend([1, 2, 3, 4]);
        raw.extend(hashes.iter().flatten());
        let roots = trees.iter().map(|t| t.last().unwrap()[0]).collect();
        (raw, leaves, roots)
    }

    #[test]
    fn the_walk_recomputes_every_root_and_reads_the_whole_stream() {
        let heights = [6, 4];
        for seed in 0..200usize {
            let mut state = seed * 2654435761 + 1;
            let mut next = |bound: usize| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 33) % bound
            };
            let indices = [
                (0..2 + next(11))
                    .map(|_| next(1 << heights[0]))
                    .collect::<Vec<_>>(),
                (0..2 + next(11))
                    .map(|_| next(1 << heights[1]))
                    .collect::<Vec<_>>(),
            ];
            let (raw, leaves, roots) = fixture(&indices, heights);
            let hash_count = (raw.len() - HEADER - 4) / 32;
            let packet = encode(&raw, 1, hash_count, &leaves, &indices).unwrap();
            assert_eq!(packet[MODE_AT], MODE);
            assert_eq!(packet[HEADER..HEADER + 4], [1, 2, 3, 4]);
            assert_eq!(packet[HEADER + 4..HEADER + 36], [7; 32]);
            assert_eq!(packet[HEADER + 36..HEADER + 68], [9; 32]);
            assert!(packet.len() <= raw.len());

            let stream = &packet[HEADER + 68..];
            let pairs: usize = indices.iter().map(Vec::len).sum();
            let hint_len = (2 * pairs).div_ceil(32) * 32;
            assert!(stream[2 * pairs..hint_len].iter().all(|&b| b == 0));
            let words: Vec<Digest> = stream[hint_len..]
                .chunks(32)
                .map(|w| w.try_into().unwrap())
                .collect();
            let mut at = 0;
            let mut hint_at = 0;
            for (round, list) in indices.iter().enumerate() {
                let hint: Vec<(usize, u8)> = stream[hint_at..hint_at + 2 * list.len()]
                    .chunks(2)
                    .map(|p| (p[0] as usize, p[1]))
                    .collect();
                hint_at += 2 * list.len();
                assert_eq!(hint, hints(list, heights[round]));
                let trees: &[usize] = if round == 0 { &[0, 1] } else { &[2] };
                for &t in trees {
                    let (root, read) = walk(
                        &hint,
                        list,
                        |q| leaf(t, list[q]),
                        &words[at..],
                        heights[round],
                    );
                    assert_eq!(root, roots[t], "seed {seed}");
                    at += read;
                }
            }
            assert_eq!(at, words.len(), "every sibling is read exactly once");
        }
    }

    #[test]
    fn a_repeated_index_is_sent_once() {
        let (raw, leaves, _) = fixture(&[vec![5, 5, 5], vec![3]], [6, 4]);
        let hash_count = (raw.len() - HEADER - 4) / 32;
        let packet = encode(&raw, 1, hash_count, &leaves, &[vec![5, 5, 5], vec![3]]).unwrap();
        // One path of six under each of two roots, and one of four.
        assert_eq!(packet.len(), HEADER + 4 + 64 + 32 + 32 * (6 + 6 + 4));
        assert_eq!(
            packet[HEADER + 68..HEADER + 76],
            [0, 0xff, 1, 0xff, 2, 6, 0, 4]
        );
    }

    #[test]
    fn shapes_that_are_not_this_profile_are_refused() {
        let indices = [vec![1, 2], vec![3]];
        let (raw, leaves, _) = fixture(&indices, [6, 4]);
        let hash_count = (raw.len() - HEADER - 4) / 32;
        let refused = |raw: &[u8], leaves: &[LeafRange], indices: &[Vec<usize>]| {
            encode(raw, 1, hash_count, leaves, indices).is_err()
        };
        let mut other = raw.clone();
        other[MODE_AT] = 1;
        assert!(refused(&other, &leaves, &indices));
        assert!(refused(&raw[..raw.len() - 1], &leaves, &indices));
        assert!(refused(&raw, &leaves, &[vec![1, 2]]));
        assert!(refused(&raw, &leaves, &[vec![1, 64], vec![3]]));
        assert!(refused(&raw, &leaves, &[vec![1, 2], vec![16]]));
        assert!(refused(&raw, &leaves, &[vec![1, 2, 3], vec![3]]));
        assert!(refused(&raw, &leaves[..leaves.len() - 1], &indices));
    }
}
