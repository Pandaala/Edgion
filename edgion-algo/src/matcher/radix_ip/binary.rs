//! Shared Patricia tree construction, DFS freeze, and IP lookup.

use std::mem;

use super::error::IpRadixError;

pub(super) trait BitKey: Copy {
    const WIDTH: u8;

    fn bit_at(self, depth: u8) -> bool;
    fn common_prefix_len(self, other: Self) -> u8;
}

impl BitKey for u32 {
    const WIDTH: u8 = 32;

    #[inline]
    fn bit_at(self, depth: u8) -> bool {
        ((self >> (Self::WIDTH - 1 - depth)) & 1) != 0
    }

    #[inline]
    fn common_prefix_len(self, other: Self) -> u8 {
        (self ^ other).leading_zeros() as u8
    }
}

impl BitKey for u128 {
    const WIDTH: u8 = 128;

    #[inline]
    fn bit_at(self, depth: u8) -> bool {
        ((self >> (Self::WIDTH - 1 - depth)) & 1) != 0
    }

    #[inline]
    fn common_prefix_len(self, other: Self) -> u8 {
        (self ^ other).leading_zeros() as u8
    }
}

#[derive(Debug)]
pub(super) struct BuildNode<K> {
    // Only the high prefix_len bits matter. A fork can reuse either child's key.
    pub(super) prefix: K,
    pub(super) left: Option<Box<Self>>,
    pub(super) right: Option<Box<Self>>,
    pub(super) label_id: u16,
    pub(super) prefix_len: u8,
}

impl<K: BitKey> BuildNode<K> {
    fn new(prefix: K, prefix_len: u8, label_id: u16) -> Self {
        Self {
            prefix,
            left: None,
            right: None,
            label_id,
            prefix_len,
        }
    }

    fn child_for(&mut self, key: K) -> &mut Option<Box<Self>> {
        if key.bit_at(self.prefix_len) {
            &mut self.right
        } else {
            &mut self.left
        }
    }
}

#[derive(Debug)]
pub(super) struct BinaryRadixBuilder<K: BitKey> {
    pub(super) root: Option<Box<BuildNode<K>>>,
}

impl<K: BitKey> BinaryRadixBuilder<K> {
    pub(super) fn new() -> Self {
        Self { root: None }
    }

    pub(super) fn insert(&mut self, key: K, prefix_len: u8, label_id: u16, cidr_str: &str) -> Result<(), IpRadixError> {
        debug_assert!(label_id != 0, "label_id 0 is reserved");
        debug_assert!(prefix_len <= K::WIDTH, "prefix length exceeds key width");
        let mut slot = &mut self.root;
        while let Some(node) = slot {
            let shared = key.common_prefix_len(node.prefix).min(prefix_len);
            if shared < node.prefix_len {
                // Split inside a compressed edge. The new prefix either ends
                // here or diverges from the old subtree at the next bit.
                let mut parent = BuildNode::new(key, shared, 0);
                if shared == prefix_len {
                    parent.label_id = label_id;
                } else {
                    *parent.child_for(key) = Some(Box::new(BuildNode::new(key, prefix_len, label_id)));
                }
                let old = mem::replace(node, Box::new(parent));
                let old_prefix = old.prefix;
                *node.child_for(old_prefix) = Some(old);
                return Ok(());
            }

            if prefix_len == node.prefix_len {
                if node.label_id != 0 && node.label_id != label_id {
                    return Err(IpRadixError::DuplicateCidr {
                        cidr: cidr_str.to_string(),
                        existing_label: format!("#{}", node.label_id),
                        new_label: format!("#{label_id}"),
                    });
                }
                node.label_id = label_id;
                return Ok(());
            }
            slot = node.child_for(key);
        }
        *slot = Some(Box::new(BuildNode::new(key, prefix_len, label_id)));
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub(super) fn freeze(self) -> Result<FrozenBinaryRadixTree<K>, IpRadixError> {
        let root = self.root.ok_or(IpRadixError::EmptyTree)?;
        let node_count = count_nodes(&root);
        if node_count > u32::MAX as usize {
            return Err(IpRadixError::TooManyNodes {
                count: node_count,
                max: u32::MAX as usize,
            });
        }

        let mut nodes = Vec::with_capacity(node_count);
        flatten_node(&mut nodes, &root);
        Ok(FrozenBinaryRadixTree { nodes })
    }
}

impl<K: BitKey> Default for BinaryRadixBuilder<K> {
    fn default() -> Self {
        Self::new()
    }
}

/// A prefix terminal or a two-way fork. Child index zero means absent.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FlatNode<K> {
    prefix: K,
    left_index: u32,
    right_index: u32,
    label_id: u16,
    prefix_len: u8,
}

#[derive(Debug, Clone)]
pub(super) struct FrozenBinaryRadixTree<K: BitKey> {
    nodes: Vec<FlatNode<K>>,
}

impl<K: BitKey> FrozenBinaryRadixTree<K> {
    #[inline]
    pub(super) fn match_key<const FIRST_MATCH: bool>(&self, key: K) -> Option<u16> {
        let mut node_idx = 0;
        let mut last_match = None;

        loop {
            let node = self.nodes.get(node_idx)?;
            // Check every skipped bit before accepting a label, including at
            // the root. A mismatch keeps any covering ancestor's label.
            if key.common_prefix_len(node.prefix) < node.prefix_len {
                break;
            }
            if node.label_id != 0 {
                if FIRST_MATCH {
                    return Some(node.label_id);
                }
                last_match = Some(node.label_id);
            }

            if node.prefix_len >= K::WIDTH {
                break;
            }
            let next_idx = if key.bit_at(node.prefix_len) {
                node.right_index
            } else {
                node.left_index
            };
            if next_idx == 0 {
                break;
            }
            node_idx = next_idx as usize;
        }

        last_match
    }
}

fn count_nodes<K>(node: &BuildNode<K>) -> usize {
    let left_count = node.left.as_deref().map_or(0, count_nodes);
    let right_count = node.right.as_deref().map_or(0, count_nodes);
    1 + left_count + right_count
}

/// The checked node count bounds every index. DFS pre-order reserves zero
/// for the root, so no child can collide with the absent-child sentinel.
fn flatten_node<K: Copy>(nodes: &mut Vec<FlatNode<K>>, node: &BuildNode<K>) -> u32 {
    let index = nodes.len();
    nodes.push(FlatNode {
        prefix: node.prefix,
        left_index: 0,
        right_index: 0,
        label_id: node.label_id,
        prefix_len: node.prefix_len,
    });
    if let Some(left) = &node.left {
        nodes[index].left_index = flatten_node(nodes, left);
    }
    if let Some(right) = &node.right {
        nodes[index].right_index = flatten_node(nodes, right);
    }
    index as u32
}

#[cfg(test)]
#[path = "../../../tests/unit/matcher/radix_ip/binary_test.rs"]
mod tests;
