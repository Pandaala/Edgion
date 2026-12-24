use super::*;
use crate::matcher::radix_ip::{FrozenIpV4RadixTree, FrozenIpV6RadixTree};

#[test]
fn flat_node_layout_remains_compact() {
    assert_eq!(std::mem::size_of::<FlatNode<u32>>(), 16);
    assert!(std::mem::size_of::<FlatNode<u128>>() <= 32);
    assert_eq!(
        std::mem::size_of::<FrozenBinaryRadixTree<u32>>(),
        std::mem::size_of::<Vec<FlatNode<u32>>>()
    );
    assert_eq!(
        std::mem::size_of::<FrozenBinaryRadixTree<u128>>(),
        std::mem::size_of::<Vec<FlatNode<u128>>>()
    );
    assert_eq!(
        std::mem::size_of::<FrozenIpV4RadixTree>(),
        std::mem::size_of::<Vec<FlatNode<u32>>>()
    );
    assert_eq!(
        std::mem::size_of::<FrozenIpV6RadixTree>(),
        std::mem::size_of::<Vec<FlatNode<u128>>>()
    );
}

#[test]
fn flattening_preserves_dfs_indices_and_zero_sentinel() {
    let mut builder = BinaryRadixBuilder::<u32>::new();
    builder.insert(0, 1, 1, "0.0.0.0/1").unwrap();
    builder.insert(1 << 31, 1, 2, "128.0.0.0/1").unwrap();

    let tree = builder.freeze().unwrap();
    // The root's representative key is immaterial for a zero-bit prefix.
    let topology: Vec<_> = tree
        .nodes
        .iter()
        .map(|n| (n.left_index, n.right_index, n.prefix_len, n.label_id))
        .collect();
    assert_eq!(topology, [(1, 2, 0, 0), (0, 0, 1, 1), (0, 0, 1, 2)]);
    assert_eq!(tree.match_key::<false>(0), Some(1));
    assert_eq!(tree.match_key::<false>(u32::MAX), Some(2));
}

#[test]
fn membership_stops_at_first_terminal_for_both_key_widths() {
    use std::cell::Cell;

    #[derive(Clone, Copy)]
    struct CountedKey<'a, K> {
        key: K,
        reads: &'a Cell<usize>,
    }
    impl<K: BitKey> BitKey for CountedKey<'_, K> {
        const WIDTH: u8 = K::WIDTH;

        fn bit_at(self, depth: u8) -> bool {
            self.key.bit_at(depth)
        }

        fn common_prefix_len(self, other: Self) -> u8 {
            self.reads.set(self.reads.get() + 1);
            self.key.common_prefix_len(other.key)
        }
    }
    fn check<K: BitKey>(key: K, first_prefix: u8) {
        let reads = Cell::new(0);
        let counted = CountedKey { key, reads: &reads };
        let mut builder = BinaryRadixBuilder::new();
        builder.insert(counted, first_prefix, 1, "broad").unwrap();
        builder.insert(counted, K::WIDTH, 2, "host").unwrap();
        let tree = builder.freeze().unwrap();
        reads.set(0);
        assert_eq!(tree.match_key::<true>(counted), Some(1));
        assert_eq!(reads.get(), 1);
        reads.set(0);
        assert_eq!(tree.match_key::<false>(counted), Some(2));
        assert_eq!(reads.get(), 2);
    }
    check(0xc0000207_u32, 0);
    check(0xc0000207_u32, 24);
    check(0x20010db8000000000000000000000007_u128, 0);
    check(0x20010db8000000000000000000000007_u128, 32);
}

#[test]
fn sparse_hosts_keep_only_terminals_and_forks() {
    let mut builder = BinaryRadixBuilder::<u128>::new();
    for i in 0..1024u128 {
        builder.insert(i.reverse_bits() | i, 128, 1, "host").unwrap();
    }
    let expected = 2 * 1024 - 1;
    assert_eq!(count_nodes(builder.root.as_deref().unwrap()), expected);
    let tree = builder.freeze().unwrap();
    assert_eq!(tree.nodes.len(), expected);
    for (idx, node) in tree.nodes.iter().enumerate() {
        if node.label_id == 0 {
            assert!(node.left_index as usize > idx);
            assert!(node.right_index as usize > idx);
        } else {
            assert_eq!(node.prefix_len, 128);
        }
    }
    for i in 0..1024u128 {
        let key = i.reverse_bits() | i;
        assert_eq!(tree.match_key::<false>(key), Some(1));
        assert_eq!(tree.match_key::<true>(key ^ (1 << 63)), None);
    }
}

#[test]
fn skipped_bits_are_checked_before_accepting_a_label() {
    let mut builder = BinaryRadixBuilder::<u128>::new();
    let base = 0x20010db8000000000000000000000000;
    builder.insert(base | 1, 128, 1, "host").unwrap();
    builder.insert(base | 2, 128, 2, "sibling").unwrap();
    // Promote the existing fork to a terminal and then add a shorter parent.
    builder.insert(base, 126, 3, "subnet").unwrap();
    builder.insert(base, 32, 4, "parent").unwrap();
    assert!(matches!(
        builder.insert(base, 126, 5, "conflict"),
        Err(IpRadixError::DuplicateCidr { .. })
    ));
    let tree = builder.freeze().unwrap();
    assert_eq!(tree.nodes.len(), 4);
    assert_eq!(tree.match_key::<false>(base | 1), Some(1));
    assert_eq!(tree.match_key::<false>(base | 2), Some(2));
    assert_eq!(tree.match_key::<false>(base | 3), Some(3));
    assert_eq!(tree.match_key::<false>(base | 4), Some(4));
    assert_eq!(tree.match_key::<false>(base ^ (1 << 96)), None);
    assert_eq!(tree.match_key::<true>(base ^ (1 << 96)), None);
}

#[test]
fn both_modes_match_a_linear_prefix_scan_in_either_insertion_order() {
    // Use an independent mask-based oracle over every possible prefix length.
    // Mix nested prefixes with unrelated branches and probe their boundaries.
    fn check<K: BitKey + Into<u128>>(convert: impl Fn(u128) -> K) {
        let width = K::WIDTH;
        let mut seed = 0x9e3779b97f4a7c15d1b54a32d192ed03u128;
        let mut rules = Vec::new();
        let mut queries = Vec::new();
        for len in 0..=width {
            seed ^= seed << 23;
            seed ^= seed >> 17;
            seed ^= seed << 26;
            let mask = if len == 0 {
                0
            } else {
                (u128::MAX >> (128 - len)) << (width - len)
            };
            let key = if len % 3 == 0 { 0 } else { seed };
            let prefix = key & mask;
            rules.push((prefix, mask, u16::from(len) + 1));
            queries.extend([key, prefix, prefix | !mask, seed]);
            if len > 0 {
                queries.push(prefix ^ (1 << (width - len)));
            }
        }
        for include_default in [false, true] {
            let entries = &rules[usize::from(!include_default)..];
            for reverse in [false, true] {
                let mut builder = BinaryRadixBuilder::new();
                let mut lc_builder = BinaryRadixBuilder::new();
                for i in 0..entries.len() {
                    let (prefix, _, id) = entries[if reverse { entries.len() - 1 - i } else { i }];
                    builder.insert(convert(prefix), (id - 1) as u8, id, "rule").unwrap();
                    lc_builder.insert(convert(prefix), (id - 1) as u8, id, "rule").unwrap();
                }
                let tree = builder.freeze().unwrap();
                let lc = crate::matcher::radix_ip::lc_trie::FrozenLcTrie::freeze(lc_builder).unwrap();
                for &q in &queries {
                    let mut hits = entries.iter().filter(|&&(prefix, mask, _)| q & mask == prefix);
                    let first = hits.clone().next().map(|r| r.2);
                    let last = hits.next_back().map(|r| r.2);
                    assert_eq!(tree.match_key::<true>(convert(q)), first, "{q:x}");
                    assert_eq!(tree.match_key::<false>(convert(q)), last, "{q:x}");
                    assert_eq!(lc.match_key::<true>(convert(q)), first, "{q:x}");
                    assert_eq!(lc.match_key::<false>(convert(q)), last, "{q:x}");
                }
            }
        }
    }
    check(|v| v as u32);
    check(|v| v);
}
