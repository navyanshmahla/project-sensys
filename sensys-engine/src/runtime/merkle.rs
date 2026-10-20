//! RFC 9162 (Certificate Transparency v2) Merkle tree hashing.
//!
//! Entries are 32-byte digests. `MTH({}) = H()`, leaves are `H(0x00 || d)`,
//! interior nodes are `H(0x01 || left || right)`, and a tree of `n` entries splits
//! at `k`, the largest power of two smaller than `n`.

use sha2::{Digest, Sha256};

pub type Hash = [u8; 32];

pub fn leaf_hash(entry: &Hash) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update([0x00]);
    hasher.update(entry);
    hasher.finalize().into()
}

pub fn node_hash(left: &Hash, right: &Hash) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update([0x01]);
    hasher.update(left);
    hasher.update(right);
    hasher.finalize().into()
}

fn empty_hash() -> Hash {
    Sha256::digest([]).into()
}

/// Largest power of two strictly smaller than `n` (`n >= 2`).
fn split(n: usize) -> usize {
    debug_assert!(n >= 2);
    1 << (usize::BITS - 1 - (n - 1).leading_zeros())
}

/// Merkle tree head over `entries`.
pub fn mth(entries: &[Hash]) -> Hash {
    match entries.len() {
        0 => empty_hash(),
        1 => leaf_hash(&entries[0]),
        n => {
            let k = split(n);
            node_hash(&mth(&entries[..k]), &mth(&entries[k..]))
        }
    }
}

/// Append-only log with O(log n) state for the current root.
///
/// `frontier` holds the roots of the perfect subtrees of the binary
/// decomposition of `size`, largest first.
#[derive(Debug, Clone, Default)]
pub struct CompactRange {
    size: u64,
    frontier: Vec<(u64, Hash)>,
}

impl CompactRange {
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn push(&mut self, entry: &Hash) {
        self.frontier.push((1, leaf_hash(entry)));
        while self.frontier.len() >= 2 {
            let (right_size, right) = self.frontier[self.frontier.len() - 1];
            let (left_size, left) = self.frontier[self.frontier.len() - 2];
            if left_size != right_size {
                break;
            }
            self.frontier.truncate(self.frontier.len() - 2);
            self.frontier
                .push((left_size * 2, node_hash(&left, &right)));
        }
        self.size += 1;
    }

    pub fn root(&self) -> Hash {
        let mut iter = self.frontier.iter().rev();
        let Some((_, last)) = iter.next() else {
            return empty_hash();
        };
        iter.fold(*last, |acc, (_, left)| node_hash(left, &acc))
    }
}

/// RFC 9162 §2.1.4.1 consistency proof from the first `old_size` entries to all of `entries`.
pub fn consistency_proof(old_size: usize, entries: &[Hash]) -> Vec<Hash> {
    let mut proof = Vec::new();
    if old_size > 0 && old_size < entries.len() {
        subproof(old_size, entries, true, &mut proof);
    }
    proof
}

fn subproof(m: usize, entries: &[Hash], complete: bool, proof: &mut Vec<Hash>) {
    let n = entries.len();
    if m == n {
        if !complete {
            proof.push(mth(entries));
        }
        return;
    }
    let k = split(n);
    if m <= k {
        subproof(m, &entries[..k], complete, proof);
        proof.push(mth(&entries[k..]));
    } else {
        subproof(m - k, &entries[k..], false, proof);
        proof.push(mth(&entries[..k]));
    }
}

/// RFC 9162 §2.1.4.2 consistency proof verification.
pub fn verify_consistency(
    old_size: u64,
    new_size: u64,
    old_root: &Hash,
    new_root: &Hash,
    proof: &[Hash],
) -> bool {
    if old_size > new_size {
        return false;
    }
    if old_size == new_size {
        return proof.is_empty() && old_root == new_root;
    }
    if old_size == 0 {
        return proof.is_empty();
    }
    if proof.is_empty() {
        return false;
    }

    let mut path: Vec<Hash> = Vec::with_capacity(proof.len() + 1);
    if old_size.is_power_of_two() {
        path.push(*old_root);
    }
    path.extend_from_slice(proof);

    let mut fn_ = old_size - 1;
    let mut sn = new_size - 1;
    while fn_ & 1 == 1 {
        fn_ >>= 1;
        sn >>= 1;
    }

    let mut fr = path[0];
    let mut sr = path[0];
    for c in &path[1..] {
        if sn == 0 {
            return false;
        }
        if fn_ & 1 == 1 || fn_ == sn {
            fr = node_hash(c, &fr);
            sr = node_hash(c, &sr);
            if fn_ & 1 == 0 {
                while fn_ & 1 == 0 && fn_ != 0 {
                    fn_ >>= 1;
                    sn >>= 1;
                }
            }
        } else {
            sr = node_hash(&sr, c);
        }
        fn_ >>= 1;
        sn >>= 1;
    }

    &fr == old_root && &sr == new_root && sn == 0
}

/// Multiproof for the entries at `known` (sorted, unique positions): the
/// hashes of every maximal subtree containing no known entry, in left-to-right order.
pub fn multiproof(entries: &[Hash], known: &[usize]) -> Vec<Hash> {
    let mut proof = Vec::new();
    multiproof_rec(entries, 0, known, &mut proof);
    proof
}

fn multiproof_rec(entries: &[Hash], offset: usize, known: &[usize], proof: &mut Vec<Hash>) {
    if known.is_empty() {
        proof.push(mth(entries));
        return;
    }
    if entries.len() == 1 {
        return;
    }
    let k = split(entries.len());
    let cut = known.partition_point(|&position| position < offset + k);
    multiproof_rec(&entries[..k], offset, &known[..cut], proof);
    multiproof_rec(&entries[k..], offset + k, &known[cut..], proof);
}

/// Recomputes the tree head of `size` entries from the known entries
/// (sorted by position) and their multiproof. `None` if the proof does not fit.
pub fn multiproof_root(size: usize, known: &[(usize, Hash)], proof: &[Hash]) -> Option<Hash> {
    if size == 0 {
        return (known.is_empty() && proof.is_empty()).then(empty_hash);
    }
    if known.windows(2).any(|pair| pair[0].0 >= pair[1].0)
        || known.last().is_some_and(|(position, _)| *position >= size)
    {
        return None;
    }
    let mut proof = proof.iter();
    let root = multiproof_root_rec(size, 0, known, &mut proof)?;
    proof.next().is_none().then_some(root)
}

fn multiproof_root_rec(
    size: usize,
    offset: usize,
    known: &[(usize, Hash)],
    proof: &mut std::slice::Iter<'_, Hash>,
) -> Option<Hash> {
    if known.is_empty() {
        return proof.next().copied();
    }
    if size == 1 {
        return Some(leaf_hash(&known[0].1));
    }
    let k = split(size);
    let cut = known.partition_point(|(position, _)| *position < offset + k);
    let left = multiproof_root_rec(k, offset, &known[..cut], proof)?;
    let right = multiproof_root_rec(size - k, offset + k, &known[cut..], proof)?;
    Some(node_hash(&left, &right))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(n: usize) -> Vec<Hash> {
        (0..n)
            .map(|i| Sha256::digest((i as u64).to_be_bytes()).into())
            .collect()
    }

    #[test]
    fn compact_range_matches_mth() {
        let all = entries(70);
        let mut range = CompactRange::default();
        assert_eq!(range.root(), mth(&[]));
        for (i, entry) in all.iter().enumerate() {
            range.push(entry);
            assert_eq!(range.root(), mth(&all[..=i]), "size {}", i + 1);
        }
    }

    #[test]
    fn consistency_proofs_verify_for_every_prefix() {
        let all = entries(33);
        for n in 1..=all.len() {
            let new_root = mth(&all[..n]);
            for m in 1..=n {
                let proof = consistency_proof(m, &all[..n]);
                let old_root = mth(&all[..m]);
                assert!(
                    verify_consistency(m as u64, n as u64, &old_root, &new_root, &proof),
                    "m={m} n={n}"
                );
                if m < n {
                    let mut wrong = old_root;
                    wrong[0] ^= 1;
                    assert!(!verify_consistency(
                        m as u64, n as u64, &wrong, &new_root, &proof
                    ));
                }
            }
        }
    }

    #[test]
    fn multiproofs_recompute_root() {
        let all = entries(13);
        let root = mth(&all);
        for mask in [0u32, 1, 0b1010_0000_0001, 0x1fff, 0b0110_0110_0110] {
            let positions: Vec<usize> = (0..all.len()).filter(|i| mask >> i & 1 == 1).collect();
            let proof = multiproof(&all, &positions);
            let known: Vec<_> = positions.iter().map(|&i| (i, all[i])).collect();
            assert_eq!(multiproof_root(all.len(), &known, &proof), Some(root));

            if let Some((position, _)) = known.first() {
                let mut tampered = known.clone();
                tampered[0].1[0] ^= 1;
                assert_ne!(
                    multiproof_root(all.len(), &tampered, &proof),
                    Some(root),
                    "{position}"
                );
            }
        }
    }

    #[test]
    fn matches_ct_merkle_reference_implementation() {
        let all = entries(40);
        let mut reference =
            ct_merkle::mem_backed_tree::MemoryBackedTree::<sha2_next::Sha256, Hash>::new();
        for (i, entry) in all.iter().enumerate() {
            reference.push(*entry);
            let n = i + 1;
            assert_eq!(
                reference.root().as_bytes().as_slice(),
                mth(&all[..n]).as_slice()
            );
            for m in 1..n {
                let expected = reference.prove_consistency(n - m);
                let ours: Vec<u8> = consistency_proof(m, &all[..n]).concat();
                assert_eq!(expected.as_bytes(), ours.as_slice(), "m={m} n={n}");
            }
        }
    }
}
