//! Live counters private to one listener. A counter exists exactly while
//! at least one admission or stream owns a slot. No eviction or timeouts.

use parking_lot::Mutex;
use std::collections::{hash_map::RandomState, HashMap};
use std::hash::BuildHasher;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const SHARDS: usize = 16;
const MAX_SOURCES: usize = 65_536;

pub(super) struct SourceConnections {
    shards: [Mutex<HashMap<IpAddr, u64>>; SHARDS],
    hash: RandomState,
    sources: AtomicUsize,
    capacity: usize,
}

impl Default for SourceConnections {
    fn default() -> Self {
        Self {
            shards: Default::default(),
            hash: RandomState::new(),
            sources: AtomicUsize::new(0),
            capacity: MAX_SOURCES,
        }
    }
}

impl SourceConnections {
    fn shard(&self, ip: IpAddr) -> &Mutex<HashMap<IpAddr, u64>> {
        &self.shards[self.hash.hash_one(ip) as usize % SHARDS]
    }

    /// Return the ordinal under the same lock as the increment. All entries
    /// compare against this value, even if other admissions finish meanwhile.
    pub(super) fn acquire(self: &Arc<Self>, ip: IpAddr) -> Option<(SourceConnectionSlot, u64)> {
        let mut shard = self.shard(ip).lock();
        let ordinal = if let Some(count) = shard.get_mut(&ip) {
            *count = count.checked_add(1)?;
            *count
        } else {
            // Only distinct keys compete for the listener-wide budget.
            self.sources
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    (n < self.capacity).then_some(n + 1)
                })
                .ok()?;
            shard.insert(ip, 1);
            1
        };
        Some((
            SourceConnectionSlot {
                owner: Arc::clone(self),
                ip,
            },
            ordinal,
        ))
    }
}

/// Non-cloneable. Never retain a plugin generation or expose peer data in Debug.
pub(super) struct SourceConnectionSlot {
    owner: Arc<SourceConnections>,
    ip: IpAddr,
}

impl Drop for SourceConnectionSlot {
    fn drop(&mut self) {
        let mut shard = self.owner.shard(self.ip).lock();
        if let Some(count) = shard.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                shard.remove(&self.ip);
                self.owner.sources.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/stream/source_connections_test.rs"]
mod tests;
