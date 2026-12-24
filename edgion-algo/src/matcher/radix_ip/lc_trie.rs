//! Freeze a Patricia tree into contiguous blocks of sibling nodes.

use super::binary::{BinaryRadixBuilder, BitKey, BuildNode};
use super::error::IpRadixError;

const MAX_STRIDE: u8 = 6;
const EMPTY: u8 = u8::MAX;

#[derive(Debug, Clone, Copy)]
#[repr(C)]
struct LcNode<K> {
    prefix: K,
    // Zero means leaf. For a unary terminal, stride zero selects its only
    // child unconditionally and the child's prefix check verifies the edge.
    child_base: u32,
    label_id: u16,
    prefix_len: u8,
    stride: u8,
}

#[derive(Debug, Clone)]
pub(super) struct FrozenLcTrie<K> {
    nodes: Box<[LcNode<K>]>,
}

#[inline]
fn slot<K: BitKey + Into<u128>>(key: K, depth: u8, stride: u8) -> usize {
    if stride == 0 {
        return 0;
    }
    (key.into() >> (K::WIDTH - depth - stride)) as usize & ((1 << stride) - 1)
}

// Each fork crossed adds one occupied slot. A compressed edge adds none.
// Stop before any intermediate terminal so every label remains observable.
fn count_forks<K>(node: &BuildNode<K>, start: u8, limit: &mut u8, forks: &mut [usize; MAX_STRIDE as usize]) {
    let depth = node.prefix_len - start;
    if depth >= *limit {
        return;
    }
    if depth != 0 && node.label_id != 0 {
        *limit = depth;
        return;
    }
    if let (Some(left), Some(right)) = (&node.left, &node.right) {
        forks[depth as usize] += 1;
        count_forks(left, start, limit, forks);
        count_forks(right, start, limit, forks);
    }
}

fn choose_stride<K: BitKey>(node: &BuildNode<K>) -> u8 {
    if node.left.is_none() || node.right.is_none() {
        return 0;
    }
    let mut limit = MAX_STRIDE.min(K::WIDTH - node.prefix_len);
    let mut forks = [0; MAX_STRIDE as usize];
    count_forks(node, node.prefix_len, &mut limit, &mut forks);
    let mut stride = 1;
    let mut occupied = 1;
    for bits in 1..=limit {
        occupied += forks[usize::from(bits - 1)];
        // Require at least 75% occupancy. Even counting holes, a child
        // block then fits within the nodes it replaces (2 * occupied - 2).
        if occupied * 4 >= 3 << bits {
            stride = bits;
        }
    }
    stride
}

fn emit<K: BitKey + Into<u128>>(
    node: BuildNode<K>,
    nodes: &mut Vec<LcNode<K>>,
    index: usize,
) -> Result<(), IpRadixError> {
    let stride = choose_stride(&node);
    let mut frozen = LcNode {
        prefix: node.prefix,
        child_base: 0,
        label_id: node.label_id,
        prefix_len: node.prefix_len,
        stride,
    };
    if node.left.is_some() || node.right.is_some() {
        let base = nodes.len();
        let count = base.saturating_add(1 << stride);
        if count > u32::MAX as usize {
            return Err(IpRadixError::TooManyNodes {
                count,
                max: u32::MAX as usize,
            });
        }
        frozen.child_base = base as u32;
        nodes.resize(
            count,
            LcNode {
                prefix_len: EMPTY,
                ..frozen
            },
        );
        emit_children(node, &frozen, nodes)?;
    }
    nodes[index] = frozen;
    Ok(())
}

// Reserve siblings before their descendants. Only frontier nodes need slots.
fn emit_children<K: BitKey + Into<u128>>(
    node: BuildNode<K>,
    parent: &LcNode<K>,
    nodes: &mut Vec<LcNode<K>>,
) -> Result<(), IpRadixError> {
    for child in [node.left, node.right].into_iter().flatten() {
        if child.prefix_len < parent.prefix_len + parent.stride {
            debug_assert_eq!(child.label_id, 0);
            emit_children(*child, parent, nodes)?;
        } else {
            let index = parent.child_base as usize + slot(child.prefix, parent.prefix_len, parent.stride);
            debug_assert_eq!(nodes[index].prefix_len, EMPTY);
            emit(*child, nodes, index)?;
        }
    }
    Ok(())
}

impl<K: BitKey + Into<u128>> FrozenLcTrie<K> {
    pub(super) fn freeze(builder: BinaryRadixBuilder<K>) -> Result<Self, IpRadixError> {
        let root = builder.root.ok_or(IpRadixError::EmptyTree)?;
        let mut nodes = vec![LcNode {
            prefix: root.prefix,
            child_base: 0,
            label_id: 0,
            prefix_len: EMPTY,
            stride: 0,
        }];
        // The depth-first traversal releases build storage incrementally.
        emit(*root, &mut nodes, 0)?;
        Ok(Self {
            nodes: nodes.into_boxed_slice(),
        })
    }

    #[inline]
    pub(super) fn match_key<const FIRST_MATCH: bool>(&self, key: K) -> Option<u16> {
        let mut index = 0;
        let mut last_match = None;
        loop {
            let node = &self.nodes[index];
            // EMPTY exceeds both key widths, so holes take the same exit as
            // a mismatch along a compressed edge.
            if key.common_prefix_len(node.prefix) < node.prefix_len {
                break;
            }
            if node.label_id != 0 {
                if FIRST_MATCH {
                    return Some(node.label_id);
                }
                last_match = Some(node.label_id);
            }
            if node.child_base == 0 {
                break;
            }
            index = node.child_base as usize + slot(key, node.prefix_len, node.stride);
        }
        last_match
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/matcher/radix_ip/lc_trie_test.rs"]
mod tests;
