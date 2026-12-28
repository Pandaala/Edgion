use super::types::{EventType, WatcherEvent};
use super::watch_batch::{JsonWatchBatch, WatchBatchCache};
use crate::conf_mgr::sync_runtime::resource_version::next_resource_version;
use edgion_resources::{WATCH_ERR_TOO_OLD_VERSION, WATCH_ERR_VERSION_UNEXPECTED};
use kube::{Resource, ResourceExt};
use serde::Serialize;
use std::collections::HashMap;

/// Event storage - circular queue
pub struct EventStore<T> {
    capacity: usize,
    cache: Vec<Option<WatcherEvent<T>>>,
    start_index: usize,
    end_index: usize,
    sync_version: u64,
    expire_sync_version: u64,
    watch_batch: WatchBatchCache,
    data: HashMap<String, T>, // Key: namespace/name or name (for cluster-scoped resources)
}

impl<T> EventStore<T> {
    // ServerCache holds the write lock for the entire mutation. Allocate here so no
    // caller can reserve a version before an unrelated write overtakes it.
    fn advance_version(&mut self) -> u64 {
        self.sync_version = next_resource_version();
        self.watch_batch.clear();
        self.sync_version
    }

    /// Publish initial data without appending a Watch event.
    pub fn init_add(&mut self, resource: T) -> u64
    where
        T: Resource,
    {
        let key = Self::resource_key(&resource);
        self.data.insert(key, resource);
        self.advance_version()
    }

    /// Clear all data and reset to initial state
    /// Used during relink to clear stale data
    pub fn clear(&mut self)
    where
        T: Clone,
    {
        self.cache = vec![None; self.capacity];
        self.start_index = 0;
        self.end_index = 0;
        self.sync_version = 0;
        self.expire_sync_version = 0;
        self.watch_batch.clear();
        self.data.clear();
    }

    pub fn apply_event(&mut self, event_type: EventType, resource: T) -> u64
    where
        T: Clone + Resource,
    {
        let key = Self::resource_key(&resource);

        match event_type {
            EventType::Add | EventType::Update => {
                // Use namespace/name as key to ensure uniqueness
                // If resource already exists, it will be replaced (update)
                self.data.insert(key, resource.clone());
            }
            EventType::Delete => {
                // Remove by namespace/name key, not version
                self.data.remove(&key);
            }
        }

        let sync_version = self.advance_version();
        self.mut_update(WatcherEvent {
            event_type,
            sync_version,
            data: resource,
        });
        sync_version
    }

    /// Generate a unique key for a resource based on namespace and name
    fn resource_key(resource: &T) -> String
    where
        T: Resource,
    {
        let namespace = resource.namespace();
        let name = resource.name_any();

        if let Some(ns) = namespace {
            format!("{}/{}", ns, name)
        } else {
            name
        }
    }

    pub fn snapshot_owned(&self) -> (Vec<T>, u64)
    where
        T: Clone,
    {
        let data = self.data.values().cloned().collect();
        (data, self.sync_version)
    }

    /// Serialize data to JSON, collecting references rather than cloning values.
    /// Avoids the full `T`-clone that `snapshot_owned` performs.
    pub fn serialize_snapshot_json(&self) -> Result<(String, u64), String>
    where
        T: Serialize,
    {
        let values: Vec<&T> = self.data.values().collect();
        let json = serde_json::to_string(&values).map_err(|e| e.to_string())?;
        Ok((json, self.sync_version))
    }

    pub(super) fn contains_key(&self, key: &str) -> bool {
        self.data.contains_key(key)
    }

    pub fn keys(&self) -> Vec<String> {
        self.data.keys().cloned().collect()
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&String, &T)> {
        self.data.iter()
    }

    /// Return the number of stored resources (O(1)).
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Current sync version (O(1) field read).
    pub fn sync_version(&self) -> u64 {
        self.sync_version
    }

    /// Get a single resource by key
    /// Key format: "namespace/name" for namespaced resources, or just "name" for cluster-scoped
    pub fn get_by_key(&self, key: &str) -> Option<T>
    where
        T: Clone,
    {
        self.data.get(key).cloned()
    }
}

impl<T: Clone> EventStore<T> {
    pub fn new(capacity: usize) -> Self {
        let capacity = if capacity == 0 { 200 } else { capacity.max(10) };
        assert!(
            capacity > 5,
            "EventStore capacity must be greater than 5, got {capacity}"
        );

        Self {
            capacity,
            cache: vec![None; capacity],
            start_index: 0,
            end_index: 0,
            sync_version: 0,
            expire_sync_version: 0,
            watch_batch: WatchBatchCache::default(),
            data: HashMap::new(),
        }
    }

    /// Add new event to circular queue
    fn mut_update(&mut self, event: WatcherEvent<T>) {
        let index = self.end_index % self.capacity;

        if self.end_index - self.start_index >= self.capacity {
            if let Some(last_event) = self.cache[index].as_ref() {
                self.expire_sync_version = last_event.sync_version;
            }
            self.start_index += 1;
        }

        self.cache[index] = Some(event);
        self.end_index += 1;
    }

    fn can_scan_from(&self, from_version: u64) -> Result<bool, String> {
        if from_version > self.sync_version {
            return Err(WATCH_ERR_VERSION_UNEXPECTED.to_owned());
        } else if from_version == self.sync_version {
            return Ok(false);
        }

        if from_version < self.expire_sync_version {
            return Err(WATCH_ERR_TOO_OLD_VERSION.to_owned());
        }

        Ok(self.end_index != self.start_index)
    }

    fn clone_events_after(&self, from_version: u64) -> Vec<WatcherEvent<T>> {
        // Walk backward to find the earliest index whose version is > from_version.
        let mut start_scan = self.end_index;
        while start_scan > self.start_index {
            let idx = (start_scan - 1) % self.capacity;
            match self.cache[idx].as_ref() {
                Some(ev) if ev.sync_version > from_version => {
                    start_scan -= 1;
                }
                _ => break,
            }
        }

        let mut events = Vec::new();
        let mut loop_index = start_scan;
        while loop_index < self.end_index {
            let idx = loop_index % self.capacity;
            if let Some(ev) = self.cache[idx].as_ref() {
                if ev.sync_version > from_version {
                    events.push(ev.clone());
                }
            }
            loop_index += 1;
        }

        events
    }

    pub(super) fn prepare_json_watch(&self, from_version: u64) -> Result<(u64, Option<JsonWatchBatch<T>>), String> {
        if !self.can_scan_from(from_version)? {
            return Ok((self.sync_version, None));
        }
        // The backward scan cannot produce any events unless its first entry qualifies.
        // InitAdd can advance the high-water mark without appending to the ring.
        let tail = &self.cache[(self.end_index - 1) % self.capacity];
        if tail.as_ref().is_none_or(|event| event.sync_version <= from_version) {
            return Ok((self.sync_version, None));
        }
        let batch = self
            .watch_batch
            .prepare(from_version, || self.clone_events_after(from_version));
        Ok((self.sync_version, Some(batch)))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/conf_sync/cache_server/store_test.rs"]
mod tests;
