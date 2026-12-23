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
//!
//! A depth-first packet is still too large for one transaction of a public
//! node, so the verifier also takes a proof in two ([`split`]). The first
//! packet, mode byte 7, is the depth-first packet without its orders and
//! siblings, and with its long runs of zero fields shortened to two bytes:
//! the verifier does everything but the Merkle walks, and keeps for its
//! sender a hash of what they have to check, the claims. The second packet,
//! mode byte 6, has the header, the sender of the first, the claims (for
//! every queried oracle its indices, four bytes each, and under each of its
//! roots the root and the leaf hashes), the orders and the siblings.

use crate::wire::{ensure, LeafRange, Result, WireError, HEADER, MODE_AT};
use p3_keccak::Keccak256Hash;
use p3_symmetric::CryptographicHasher;

/// Mode byte of a depth-first packet. It is a mode of the generated
/// verifier's entry, which the modes of [`crate::wire::Mode`] are not.
pub const MODE: u8 = 4;
/// Mode byte of the first packet of a proof sent in two transactions. The
/// verifier also takes it with its fields as they are, in mode 5.
pub const FIRST_MODE: u8 = 7;
/// Mode byte of the second.
pub const SECOND_MODE: u8 = 6;
/// Where the second packet names the sender of the first, in twenty bytes.
pub const SENDER_AT: usize = HEADER;

/// A proof for two transactions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    /// What `prepare` of the verifier takes.
    pub first: Vec<u8>,
    /// What `verifyProof` takes then, behind the verifier's selector and
    /// once the sender of the first is written at [`SENDER_AT`].
    pub second: Vec<u8>,
    /// The hash of the claims. The verifier keeps it hashed with the program
    /// key and the output digest.
    pub claims: [u8; 32],
}

/// The fewest zero fields written as a run of their own. A shorter run costs
/// the verifier more to expand than it saves in calldata. `transport.py` has
/// the same number, so that both writers give the same bytes.
const MIN_ZERO_RUN: usize = 16;
/// The most fields one run counts.
const MAX_RUN: usize = 0x7fff;
/// The bit of a run's count that says its fields follow.
const LITERAL: u16 = 0x8000;

/// `fields`, four bytes each, as runs. A run is a big-endian u16 whose low
/// fifteen bits count fields; with [`LITERAL`] set the fields follow, without
/// it they are zero and nothing follows.
fn field_runs(fields: &[u8]) -> Vec<u8> {
    let fields = fields.as_chunks::<4>().0;
    let mut runs = Vec::new();
    let push_literal = |runs: &mut Vec<u8>, fields: &[[u8; 4]]| {
        for part in fields.chunks(MAX_RUN) {
            runs.extend((LITERAL | part.len() as u16).to_be_bytes());
            runs.extend(part.as_flattened());
        }
    };

    // The fields from `literal_from` to `at` are not written yet.
    let (mut literal_from, mut at) = (0, 0);
    while at < fields.len() {
        let zeros = fields[at..].iter().take_while(|f| **f == [0; 4]).count();
        if zeros >= MIN_ZERO_RUN {
            push_literal(&mut runs, &fields[literal_from..at]);
            for part in fields[at..at + zeros].chunks(MAX_RUN) {
                runs.extend((part.len() as u16).to_be_bytes());
            }
            at += zeros;
            literal_from = at;
        } else {
            at += zeros.max(1);
        }
    }
    push_literal(&mut runs, &fields[literal_from..]);

    runs
}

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

/// The root the verifier's walk computes: `siblings_read` with the hashing.
/// `hint` is of at least one query.
fn root(
    hint: &[(usize, u8)],
    indices: &[usize],
    leaf_hashes: &[[u8; 32]],
    sibling: impl Fn(usize, usize) -> [u8; 32],
) -> [u8; 32] {
    let pair = |left: &[u8; 32], right: &[u8; 32]| -> [u8; 32] {
        Keccak256Hash.hash_iter(left.iter().chain(right).copied())
    };
    let mut finished: Vec<([u8; 32], usize)> = Vec::new();
    for &(query, top) in hint {
        if top == REPEATED {
            continue;
        }
        let mut current = leaf_hashes[query];
        for level in 0..top as usize {
            current = match finished.last() {
                Some(&(left, l)) if l == level => {
                    finished.pop();
                    pair(&left, &current)
                }
                _ if indices[query] >> level & 1 == 1 => pair(&sibling(query, level), &current),
                _ => pair(&current, &sibling(query, level)),
            };
        }
        finished.push((current, top as usize));
    }

    finished.last().expect("a walk of at least one query").0
}

/// What the packets are put together from.
struct Parts {
    /// Where the hash slots start in the raw packet.
    hashes_at: usize,
    /// The hash slots outside the paths.
    kept: Vec<u8>,
    /// The sorted orders, zero padded to whole words.
    orders: Vec<u8>,
    siblings: Vec<u8>,
    /// The claims as the second packet carries them.
    claims: Vec<u8>,
    /// Their hash, over the indices as words.
    claims_hash: [u8; 32],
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
    let parts = parts(raw, field_count, hash_count, leaves, indices)?;
    let mut packet = raw[..parts.hashes_at].to_vec();
    packet[MODE_AT] = MODE;
    packet.extend(parts.kept);
    packet.extend(parts.orders);
    packet.extend(parts.siblings);
    Ok(packet)
}

/// The two packets of the same proof ([`Split`]), the second with a zero
/// sender.
pub fn split(
    raw: &[u8],
    field_count: usize,
    hash_count: usize,
    leaves: &[LeafRange],
    indices: &[Vec<usize>],
) -> Result<Split> {
    let parts = parts(raw, field_count, hash_count, leaves, indices)?;
    let mut first = raw[..HEADER].to_vec();
    first[MODE_AT] = FIRST_MODE;
    first.extend(field_runs(&raw[HEADER..parts.hashes_at]));
    first.extend(parts.kept);

    let mut second = raw[..HEADER].to_vec();
    second[MODE_AT] = SECOND_MODE;
    second.extend([0; 20]);
    second.extend(parts.claims);
    second.extend(parts.orders);
    second.extend(parts.siblings);

    Ok(Split {
        first,
        second,
        claims: parts.claims_hash,
    })
}

fn parts(
    raw: &[u8],
    field_count: usize,
    hash_count: usize,
    leaves: &[LeafRange],
    indices: &[Vec<usize>],
) -> Result<Parts> {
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

    ensure(
        leaves
            .iter()
            .all(|leaf| leaf.field_start + leaf.field_count <= field_count),
        "a leaf exceeds the packet's fields",
    )?;
    let leaf_hash = |leaf: &LeafRange| -> [u8; 32] {
        let at = HEADER + 4 * leaf.field_start;
        Keccak256Hash.hash_iter(raw[at..at + 4 * leaf.field_count].iter().copied())
    };

    let mut hint_bytes: Vec<u8> = Vec::new();
    let mut siblings: Vec<u8> = Vec::new();
    let mut claims: Vec<u8> = Vec::new();
    let mut claim_words: Vec<u8> = Vec::new();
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
        // The second packet carries an index in four bytes.
        ensure(height <= 32, "an oracle is higher than an index is wide")?;
        ensure(
            list.iter().all(|&index| index >> height == 0),
            "a query index exceeds its oracle",
        )?;
        let hint = hints(list, height);
        for &(query, level) in &hint {
            hint_bytes.extend([query as u8, level]);
        }
        for &index in list {
            claims.extend((index as u32).to_be_bytes());
            claim_words.extend([0; 28]);
            claim_words.extend((index as u32).to_be_bytes());
        }
        let read = siblings_read(&hint);
        for tree in 0..trees {
            let leaf = |query: usize| &group[query * trees + tree];
            for &(query, level) in &read {
                siblings.extend(slot(leaf(query).path_start + level));
            }
            let leaf_hashes: Vec<[u8; 32]> = (0..list.len()).map(|q| leaf_hash(leaf(q))).collect();
            let root = root(&hint, list, &leaf_hashes, |query, level| {
                slot(leaf(query).path_start + level).try_into().unwrap()
            });
            for part in [&mut claims, &mut claim_words] {
                part.extend(root);
                part.extend(leaf_hashes.iter().flatten());
            }
        }
    }

    hint_bytes.resize(hint_bytes.len().div_ceil(32) * 32, 0);

    // The verifier puts the stream into the path region behind its word count.
    ensure(
        (hint_bytes.len() + siblings.len()) / 32 < path_end - path_first,
        "the depth-first stream does not fit the path region",
    )?;

    let mut kept = raw[hashes_at..hashes_at + 32 * path_first].to_vec();
    kept.extend(&raw[hashes_at + 32 * path_end..]);
    Ok(Parts {
        hashes_at,
        kept,
        orders: hint_bytes,
        siblings,
        claims,
        claims_hash: Keccak256Hash.hash_iter(claim_words),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Digest = [u8; 32];

    /// The one field of the leaf at `index` of the test's tree number `tree`.
    fn leaf_field(tree: usize, index: usize) -> [u8; 4] {
        [tree as u8, index as u8, (index >> 8) as u8, 0]
    }

    /// The leaf at `index` of the test's tree number `tree`.
    fn leaf(tree: usize, index: usize) -> Digest {
        Keccak256Hash.hash_iter(leaf_field(tree, index))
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
    /// queries at `indices`; and the three roots. Its fields are one before
    /// the leaves and one for each leaf.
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
        let mut fields = vec![1, 2, 3, 4];
        let mut path = |hashes: &mut Vec<Digest>, t: usize, index: usize, height: usize| {
            leaves.push(LeafRange {
                field_start: fields.len() / 4,
                field_count: 1,
                path_start: hashes.len(),
                path_len: height,
            });
            fields.extend(leaf_field(t, index));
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
        raw.extend(fields);
        raw.extend(hashes.iter().flatten());
        let roots = trees.iter().map(|t| t.last().unwrap()[0]).collect();
        (raw, leaves, roots)
    }

    /// The fields and hash slots of a fixture.
    fn counts(raw: &[u8], leaves: &[LeafRange]) -> (usize, usize) {
        let fields = 1 + leaves.len();
        (fields, (raw.len() - HEADER - 4 * fields) / 32)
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
            let (fields, hash_count) = counts(&raw, &leaves);
            let hashes_at = HEADER + 4 * fields;
            let packet = encode(&raw, fields, hash_count, &leaves, &indices).unwrap();
            assert_eq!(packet[MODE_AT], MODE);
            assert_eq!(packet[HEADER..hashes_at], raw[HEADER..hashes_at]);
            assert_eq!(packet[hashes_at..hashes_at + 32], [7; 32]);
            assert_eq!(packet[hashes_at + 32..hashes_at + 64], [9; 32]);
            assert!(packet.len() <= raw.len());

            // The two packets: the same proof, and the claims the walks check.
            let split = split(&raw, fields, hash_count, &leaves, &indices).unwrap();
            let first = &split.first;
            assert_eq!(first[MODE_AT], FIRST_MODE);
            assert_eq!(first[..MODE_AT], packet[..MODE_AT]);
            assert_eq!(first[MODE_AT + 1..HEADER], packet[MODE_AT + 1..HEADER]);
            let (expanded, runs) = expand(&first[HEADER..], fields);
            assert_eq!(expanded, packet[HEADER..hashes_at]);
            assert_eq!(first[HEADER + runs..], packet[hashes_at..hashes_at + 64]);
            let second = &split.second;
            assert_eq!(second[MODE_AT], SECOND_MODE);
            assert_eq!(second[SENDER_AT..SENDER_AT + 20], [0; 20]);
            let mut at = SENDER_AT + 20;
            let mut words = Vec::new();
            for (round, list) in indices.iter().enumerate() {
                for &index in list {
                    assert_eq!(second[at..at + 4], (index as u32).to_be_bytes());
                    words.extend([0; 28]);
                    words.extend(&second[at..at + 4]);
                    at += 4;
                }
                let trees: &[usize] = if round == 0 { &[0, 1] } else { &[2] };
                for &t in trees {
                    assert_eq!(second[at..at + 32], roots[t], "seed {seed}");
                    for (q, &index) in list.iter().enumerate() {
                        let hash = &second[at + 32 * (1 + q)..at + 32 * (2 + q)];
                        assert_eq!(hash, leaf(t, index));
                    }
                    words.extend(&second[at..at + 32 * (1 + list.len())]);
                    at += 32 * (1 + list.len());
                }
            }
            assert_eq!(second[at..], packet[hashes_at + 64..]);
            let claims: Digest = Keccak256Hash.hash_iter(words);
            assert_eq!(split.claims, claims);

            let stream = &packet[hashes_at + 64..];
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

    /// The `count` fields that `runs` starts with, and how many bytes their
    /// runs take.
    fn expand(runs: &[u8], count: usize) -> (Vec<u8>, usize) {
        let (mut fields, mut at) = (Vec::new(), 0);
        while fields.len() < 4 * count {
            let command = u16::from_be_bytes([runs[at], runs[at + 1]]);
            at += 2;
            let bytes = 4 * (command & !LITERAL) as usize;
            assert!(bytes != 0);
            if command & LITERAL == 0 {
                fields.resize(fields.len() + bytes, 0);
            } else {
                fields.extend(&runs[at..at + bytes]);
                at += bytes;
            }
        }
        (fields, at)
    }

    #[test]
    fn field_runs_expand_to_the_fields() {
        let field = |zero: bool| if zero { [0; 4] } else { [0, 0, 1, 0] };
        for (zeros, others) in [
            (1, 1),
            (15, 2),
            (16, 1),
            (17, 3),
            (40, 7),
            (70_000, 1),
            (1, 70_000),
        ] {
            for start in [true, false] {
                let lengths = if start {
                    [zeros, others, zeros]
                } else {
                    [others, zeros, others]
                };
                let fields: Vec<u8> = lengths
                    .iter()
                    .enumerate()
                    .flat_map(|(i, &n)| vec![field(start == (i % 2 == 0)); n])
                    .flatten()
                    .collect();
                let runs = field_runs(&fields);
                assert_eq!(expand(&runs, fields.len() / 4), (fields, runs.len()));
            }
        }
        assert_eq!(field_runs(&[0; 64]), [0, 16]);
        assert_eq!(field_runs(&[0; 60])[..2], [0x80, 15]);
        assert!(field_runs(&[]).is_empty());
    }

    #[test]
    fn a_repeated_index_is_sent_once() {
        let (raw, leaves, _) = fixture(&[vec![5, 5, 5], vec![3]], [6, 4]);
        let (fields, hash_count) = counts(&raw, &leaves);
        let hashes_at = HEADER + 4 * fields;
        let indices = [vec![5, 5, 5], vec![3]];
        let packet = encode(&raw, fields, hash_count, &leaves, &indices).unwrap();
        // One path of six under each of two roots, and one of four.
        assert_eq!(packet.len(), hashes_at + 64 + 32 + 32 * (6 + 6 + 4));
        assert_eq!(
            packet[hashes_at + 64..hashes_at + 72],
            [0, 0xff, 1, 0xff, 2, 6, 0, 4]
        );
    }

    #[test]
    fn shapes_that_are_not_this_profile_are_refused() {
        let indices = [vec![1, 2], vec![3]];
        let (raw, leaves, _) = fixture(&indices, [6, 4]);
        let (fields, hash_count) = counts(&raw, &leaves);
        let refused = |raw: &[u8], leaves: &[LeafRange], indices: &[Vec<usize>]| {
            encode(raw, fields, hash_count, leaves, indices).is_err()
                && split(raw, fields, hash_count, leaves, indices).is_err()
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
