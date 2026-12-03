use std::collections::BTreeMap;

/// An on-demand recency index for callers that bound memory by byte weight.
/// The caller synchronizes access, chooses when to evict, and owns value expiry.
/// Key operations and each recency iterator step take O(log n). Clearing
/// drops the tree in O(n).
/// Construction and explicit clearing leave no heap allocation. Removing the
/// last entry may retain an empty B-tree root.
pub struct DemandLru<K, V> {
    nodes: BTreeMap<K, Node<K, V>>,
    oldest: Option<K>,
    newest: Option<K>,
}

struct Node<K, V> {
    older: Option<K>,
    newer: Option<K>,
    value: V,
}

impl<K, V> Default for DemandLru<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> DemandLru<K, V> {
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            oldest: None,
            newest: None,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

impl<K: Ord + Copy, V> DemandLru<K, V> {
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.nodes.get(key).map(|node| &node.value)
    }

    /// Read and promote a key to the most recently used position.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        self.promote(key).map(|node| &node.value)
    }

    /// Insert or replace a value and make it the most recently used.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(node) = self.promote(&key) {
            return Some(std::mem::replace(&mut node.value, value));
        }
        let older = self.append(key);
        self.nodes.insert(
            key,
            Node {
                older,
                newer: None,
                value,
            },
        );
        None
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let node = self.nodes.remove(key)?;
        self.unlink(node.older, node.newer);
        Some(node.value)
    }

    pub fn pop_lru(&mut self) -> Option<V> {
        let key = self.oldest?;
        self.remove(&key)
    }

    /// Visit entries least-recent first, without updating their recency.
    pub fn iter_lru(&self) -> impl Iterator<Item = (&K, &V)> {
        let mut next = self.oldest;
        std::iter::from_fn(move || {
            let (key, node) = self.nodes.get_key_value(&next?)?;
            next = node.newer;
            Some((key, &node.value))
        })
    }

    fn promote(&mut self, key: &K) -> Option<&mut Node<K, V>> {
        if self.newest.as_ref() != Some(key) {
            let node = self.nodes.get(key)?;
            self.unlink(node.older, node.newer);
            let older = self.append(*key);
            let node = self.nodes.get_mut(key).expect("promotion keeps the key in the tree");
            node.older = older;
            node.newer = None;
            return Some(node);
        }
        self.nodes.get_mut(key)
    }

    fn append(&mut self, key: K) -> Option<K> {
        let previous = self.newest.replace(key);
        if let Some(newest) = previous {
            self.nodes
                .get_mut(&newest)
                .expect("the newest link refers to a live node")
                .newer = Some(key);
        } else {
            self.oldest = Some(key);
        }
        previous
    }

    fn unlink(&mut self, older: Option<K>, newer: Option<K>) {
        if let Some(key) = older {
            self.nodes
                .get_mut(&key)
                .expect("the older link refers to a live neighbor")
                .newer = newer;
        } else {
            self.oldest = newer;
        }
        if let Some(key) = newer {
            self.nodes
                .get_mut(&key)
                .expect("the newer link refers to a live neighbor")
                .older = older;
        } else {
            self.newest = older;
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/cache/demand_lru_test.rs"]
mod tests;
