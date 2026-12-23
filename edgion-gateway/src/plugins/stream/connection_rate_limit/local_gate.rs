//! Persistent local connection budgets, identified by plugin entry and listener port.
//!
//! Construction binds an entry once. Admission never takes the process registry
//! lock: it resolves a port under that entry's read lock, then performs one
//! coherent refill/generation/consumption transition under the bucket mutex.
//! No lock spans Redis work. Only fully replenished IP budgets can be reclaimed.

use edgion_resources::redis_rate_limit::validate_rate_limit_policy;
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocalGateParams {
    rate: u64,
    interval_ms: u64,
}

impl LocalGateParams {
    fn capacity(self) -> u128 {
        u128::from(self.rate) * 1000
    }
}

/// Token bucket shared by listener and source dimensions. Its owner supplies
/// the monotonic sample and serializes the complete admission decision.
struct GateState {
    active_generation: u64,
    params: LocalGateParams,
    milli_tokens: u128,
    last_refill_ms: u64,
}

impl GateState {
    fn new(generation: u64, params: LocalGateParams, now_ms: u64) -> Self {
        Self {
            active_generation: generation,
            params,
            milli_tokens: params.capacity(),
            last_refill_ms: now_ms,
        }
    }

    fn refill(&mut self, now_ms: u64) {
        let elapsed = now_ms - self.last_refill_ms;
        if elapsed == 0 {
            return;
        }
        let interval = self.params.interval_ms;
        if elapsed >= interval {
            self.milli_tokens = self.params.capacity();
            self.last_refill_ms = now_ms;
            return;
        }

        // Two u64 factors fit u128. Dividing before scaling avoids a third
        // overflowing factor: quotient < rate, remainder < interval.
        let product = u128::from(elapsed) * u128::from(self.params.rate);
        let interval = u128::from(interval);
        let added = (product / interval) * 1000 + ((product % interval) * 1000) / interval;
        if added != 0 {
            self.milli_tokens = (self.milli_tokens + added).min(self.params.capacity());
            self.last_refill_ms = now_ms;
        }
    }

    fn settle(&mut self, generation: u64, params: LocalGateParams, sample_ms: u64) {
        let now_ms = sample_ms.max(self.last_refill_ms);
        self.refill(now_ms);
        if generation > self.active_generation {
            if params != self.params {
                let old_capacity = self.params.capacity();
                let new_capacity = params.capacity();
                self.milli_tokens = if new_capacity > old_capacity {
                    self.milli_tokens + (new_capacity - old_capacity)
                } else {
                    self.milli_tokens.min(new_capacity)
                };
                self.params = params;
                // Old elapsed time was settled at the old rate. Start the new
                // rate here, discarding at most an uncredited milli-token fraction.
                self.last_refill_ms = now_ms;
            }
            self.active_generation = generation;
        }
    }

    fn admit(&mut self, generation: u64, params: LocalGateParams, sample_ms: u64) -> bool {
        self.settle(generation, params, sample_ms);
        if self.milli_tokens < 1000 {
            return false;
        }
        self.milli_tokens -= 1000;
        true
    }

    /// Earliest sample at which a single refill would restore full capacity.
    /// Validated rate <= 1_000_000 and interval <= i32::MAX ms.
    fn full_at(&self) -> u64 {
        let capacity = self.params.capacity();
        let missing = capacity - self.milli_tokens;
        let wait = (missing * u128::from(self.params.interval_ms)).div_ceil(capacity);
        self.last_refill_ms.saturating_add(wait as u64)
    }
}

const MAX_SOURCE_IPS: usize = 4096;

/// Private to one entry/port. A normal LRU would grant fresh credit on churn.
/// One ordered deadline per IP permits reclaiming one full bucket on a miss
/// without scanning the table or growing a queue of obsolete deadlines.
struct SourceBuckets {
    generation: u64,
    params: LocalGateParams,
    buckets: HashMap<IpAddr, GateState>,
    deadlines: BTreeSet<(u64, IpAddr)>,
}

impl SourceBuckets {
    fn new(generation: u64, params: LocalGateParams) -> Self {
        Self {
            generation,
            params,
            buckets: HashMap::new(),
            deadlines: BTreeSet::new(),
        }
    }

    fn admit(&mut self, ip: IpAddr, now: u64) -> bool {
        if let Some(bucket) = self.buckets.get_mut(&ip) {
            let previous = bucket.full_at();
            let allowed = bucket.admit(self.generation, self.params, now);
            let next = bucket.full_at();
            if previous != next {
                self.deadlines.remove(&(previous, ip));
                self.deadlines.insert((next, ip));
            }
            return allowed;
        }

        if self.buckets.len() >= MAX_SOURCE_IPS {
            let Some(&(deadline, victim)) = self.deadlines.first() else {
                return false;
            };
            if deadline > now {
                return false;
            }
            self.deadlines.pop_first();
            self.buckets.remove(&victim);
        }
        let mut bucket = GateState::new(self.generation, self.params, now);
        let allowed = bucket.admit(self.generation, self.params, now);
        self.deadlines.insert((bucket.full_at(), ip));
        self.buckets.insert(ip, bucket);
        allowed
    }
}

#[derive(Default)]
struct PortState {
    listener: Option<GateState>,
    sources: Option<Box<SourceBuckets>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LocalDenial {
    Listener,
    SourceIp,
}

impl PortState {
    fn admit(&mut self, binding: &LocalGateBinding, ip: Option<IpAddr>, now: u64) -> Result<(), LocalDenial> {
        let generation = binding.generation;
        // Advance the port's source policy even if the listener rejects. A stale
        // invocation must never recreate an expired IP with older parameters.
        let source = if let Some(params) = binding.source {
            let ip = ip.ok_or(LocalDenial::SourceIp)?;
            let table = self
                .sources
                .get_or_insert_with(|| Box::new(SourceBuckets::new(generation, params)));
            if generation > table.generation {
                table.generation = generation;
                table.params = params;
            }
            Some((table, ip))
        } else {
            None
        };

        let listener = if let Some(params) = binding.listener {
            let bucket = self
                .listener
                .get_or_insert_with(|| GateState::new(generation, params, now));
            let previous = (bucket.params, bucket.milli_tokens, bucket.last_refill_ms);
            bucket.settle(generation, params, now);
            if bucket.milli_tokens < 1000 {
                return Err(LocalDenial::Listener);
            }
            Some((bucket, previous))
        } else {
            None
        };
        // Under the port lock a local refusal never charges the other dimension.
        if let Some((table, ip)) = source {
            if !table.admit(ip, now) {
                // Keep generation changes, but do not let repeated source denials
                // discard fractions of the listener's refill on every attempt.
                if let Some((bucket, (params, balance, last))) = listener {
                    if bucket.params == params {
                        bucket.milli_tokens = balance;
                        bucket.last_refill_ms = last;
                    }
                }
                return Err(LocalDenial::SourceIp);
            }
        }
        if let Some((bucket, _)) = listener {
            bucket.milli_tokens -= 1000;
        }
        Ok(())
    }
}

struct LocalRateGate {
    origin: Instant,
    // Port-map insertion is not activation. The first locked admission chooses
    // the initial generation, even if a different generation created the slot.
    state: Mutex<PortState>,
}

impl LocalRateGate {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            state: Mutex::new(PortState::default()),
        }
    }

    fn try_acquire_with_clock(
        &self,
        binding: &LocalGateBinding,
        ip: Option<IpAddr>,
        clock: impl FnOnce() -> u64,
    ) -> Result<(), LocalDenial> {
        let mut state = self.state.lock();
        state.admit(binding, ip, clock())
    }
}

#[derive(Default)]
struct EntryGates {
    next_generation: AtomicU64,
    ports: RwLock<HashMap<u16, Arc<LocalRateGate>>>,
}

impl EntryGates {
    fn gate(&self, port: u16) -> Arc<LocalRateGate> {
        {
            let ports = self.ports.read();
            if let Some(gate) = ports.get(&port) {
                return Arc::clone(gate);
            }
        }
        let mut ports = self.ports.write();
        Arc::clone(ports.entry(port).or_insert_with(|| Arc::new(LocalRateGate::new())))
    }
}

/// The existing no-eviction budget registry, partitioned by entry for admission.
/// This is not a cache: eviction would recreate full budgets. Each sparse port
/// map is bounded by u16, but retained entry scopes still grow with config churn.
#[derive(Default)]
struct LocalGateRegistry {
    entries: Mutex<HashMap<String, Arc<EntryGates>>>,
}

impl LocalGateRegistry {
    fn bind(
        &self,
        scope: &str,
        listener: Option<LocalGateParams>,
        source: Option<LocalGateParams>,
    ) -> Option<LocalGateBinding> {
        if listener.is_none() && source.is_none() {
            return None;
        }
        for params in [listener, source].into_iter().flatten() {
            validate_rate_limit_policy(params.rate, Duration::from_millis(params.interval_ms)).ok()?;
        }
        self.bind_validated(scope, listener, source)
    }

    fn bind_validated(
        &self,
        scope: &str,
        listener: Option<LocalGateParams>,
        source: Option<LocalGateParams>,
    ) -> Option<LocalGateBinding> {
        let entry = {
            let mut entries = self.entries.lock();
            Arc::clone(entries.entry(scope.to_owned()).or_default())
        };
        let previous = entry
            .next_generation
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| value.checked_add(1))
            .ok()?;
        Some(LocalGateBinding {
            entry,
            generation: previous + 1,
            listener,
            source,
        })
    }
}

static LOCAL_GATES: LazyLock<LocalGateRegistry> = LazyLock::new(LocalGateRegistry::default);

/// One immutable runtime generation bound to a persistent entry budget.
/// The plugin publisher serializes construction across resource kinds.
/// Older callers retain their dimensions, IP selector and Redis settings.
/// Each local check uses the latest parameters activated on that port.
pub(super) struct LocalGateBinding {
    entry: Arc<EntryGates>,
    generation: u64,
    listener: Option<LocalGateParams>,
    source: Option<LocalGateParams>,
}

impl LocalGateBinding {
    pub(super) fn new(scope: &str, listener: Option<(u64, u64)>, source: Option<(u64, u64)>) -> Option<Self> {
        let params = |(rate, interval_ms)| LocalGateParams { rate, interval_ms };
        LOCAL_GATES.bind(scope, listener.map(params), source.map(params))
    }

    pub(super) fn try_acquire(&self, port: u16, ip: Option<IpAddr>) -> Result<(), LocalDenial> {
        let gate = self.entry.gate(port);
        gate.try_acquire_with_clock(self, ip, || {
            let elapsed = Instant::now().saturating_duration_since(gate.origin);
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
    }

    #[cfg(test)]
    pub(super) fn exhaust_generations_for_test(&self) {
        self.entry.next_generation.store(u64::MAX, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/stream/connection_rate_limit/local_gate_test.rs"]
mod tests;
