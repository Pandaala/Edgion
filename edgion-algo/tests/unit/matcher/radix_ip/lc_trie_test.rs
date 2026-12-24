use super::*;

#[test]
fn dense_hosts_collapse_into_one_sibling_block() {
    assert_eq!(std::mem::size_of::<LcNode<u32>>(), 12);
    assert!(std::mem::size_of::<LcNode<u128>>() <= 32);
    let mut builder = BinaryRadixBuilder::new();
    for i in (0..64u128).rev() {
        builder.insert(i, 128, i as u16 + 1, "host").unwrap();
    }
    let tree = FrozenLcTrie::freeze(builder).unwrap();
    assert_eq!(tree.nodes.len(), 65);
    assert_eq!(tree.nodes[0].stride, 6);
    assert_eq!(tree.nodes[0].prefix_len, 122);
    for i in 0..64 {
        assert_eq!(tree.match_key::<false>(i), Some(i as u16 + 1));
    }
    assert_eq!(tree.match_key::<true>(64), None);
}

#[test]
fn holes_and_skipped_bits_keep_covering_labels() {
    let mut builder = BinaryRadixBuilder::new();
    builder.insert(0u32, 0, 1, "default").unwrap();
    for i in [0u32, 1, 3] {
        builder.insert(i << 30, 32, 2, "host").unwrap();
    }
    let tree = FrozenLcTrie::freeze(builder).unwrap();
    assert_eq!(tree.nodes[0].stride, 2);
    assert_eq!(tree.nodes[3].prefix_len, EMPTY);
    assert_eq!(tree.match_key::<false>(2 << 30), Some(1));
    assert_eq!(tree.match_key::<false>(1), Some(1));
    assert_eq!(tree.match_key::<false>(0), Some(2));
    assert_eq!(tree.match_key::<true>(0), Some(1));
}

#[test]
fn unary_root_and_intermediate_terminals_survive_compression() {
    let mut builder = BinaryRadixBuilder::new();
    builder.insert(0u128, 0, 1, "default").unwrap();
    // Leave one address covered only by the intermediate /126 and the default.
    for i in (0..16).filter(|&i| i != 2) {
        builder.insert(i, 128, 3, "host").unwrap();
    }
    builder.insert(0, 126, 2, "subnet").unwrap();
    let tree = FrozenLcTrie::freeze(builder).unwrap();
    assert_eq!(tree.nodes[0].stride, 0);
    assert_eq!(tree.nodes[1].stride, 2);
    assert_eq!(tree.match_key::<false>(1 << 127), Some(1));
    assert_eq!(tree.match_key::<false>(2), Some(2));
    assert_eq!(tree.match_key::<true>(2), Some(1));
    assert_eq!(tree.match_key::<false>(3), Some(3));
    assert_eq!(tree.match_key::<true>(3), Some(1));
}

#[test]
fn all_ipv6_terminal_depths_preserve_fallback() {
    let mut builder = BinaryRadixBuilder::new();
    for depth in 0..=128 {
        builder.insert(0u128, depth, u16::from(depth) + 1, "nested").unwrap();
    }
    let tree = FrozenLcTrie::freeze(builder).unwrap();
    assert_eq!(tree.nodes.len(), 129);
    assert_eq!(tree.match_key::<false>(0), Some(129));
    for depth in 0..128 {
        let key = 1u128 << (127 - depth);
        assert_eq!(tree.match_key::<false>(key), Some(depth + 1));
        assert_eq!(tree.match_key::<true>(key), Some(1));
    }
}
