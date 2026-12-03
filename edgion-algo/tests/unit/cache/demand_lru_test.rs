use super::*;
use std::collections::VecDeque;

#[test]
fn promotion_replacement_and_peek_preserve_exact_victim_order() {
    let mut index = DemandLru::new();
    for key in [3, 1, 2] {
        assert_eq!(index.insert(key, key), None);
    }
    assert_eq!(index.get(&3), Some(&3));
    assert_eq!(index.peek(&1), Some(&1));
    assert_eq!(index.insert(2, 22), Some(2));
    assert_eq!(index.iter_lru().collect::<Vec<_>>(), [(&1, &1), (&3, &3), (&2, &22)]);
    assert_eq!(index.remove(&3), Some(3));
    assert_eq!(index.pop_lru(), Some(1));
    assert_eq!(index.pop_lru(), Some(22));
    assert_eq!(index.pop_lru(), None);
    assert!(index.is_empty());
    index.insert(9, 10);
    index.clear();
    assert_eq!(index.insert(9, 11), None);
    assert_eq!(index.pop_lru(), Some(11));
}

#[test]
fn mixed_operations_match_a_reference_queue_across_tree_splits_and_merges() {
    let mut state = 0x46578631_u32;
    let mut index = DemandLru::new();
    let mut queue = VecDeque::new();
    for value in 0..12_000 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        let key = (state >> 12) % 257;
        let position = queue.iter().position(|&(existing, _)| existing == key);
        match state >> 28 {
            0..=9 => {
                let old = position.and_then(|i| queue.remove(i));
                assert_eq!(index.insert(key, value), old.map(|(_, v)| v));
                queue.push_back((key, value));
            }
            10..=12 => {
                let old = position.and_then(|i| queue.remove(i));
                assert_eq!(index.get(&key).copied(), old.map(|(_, v)| v));
                if let Some(item) = old {
                    queue.push_back(item);
                }
            }
            13..=14 => {
                let old = position.and_then(|i| queue.remove(i));
                assert_eq!(index.remove(&key), old.map(|(_, v)| v));
            }
            _ => assert_eq!(index.pop_lru(), queue.pop_front().map(|(_, v)| v)),
        }
        assert_eq!(index.len(), queue.len());
        if value % 113 == 0 {
            assert!(index.iter_lru().map(|(k, v)| (*k, *v)).eq(queue.iter().copied()));
        }
    }
}
