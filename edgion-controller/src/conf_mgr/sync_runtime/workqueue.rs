//! Workqueue - Go controller-runtime style work queue implementation
//!
//! Provides a generic workqueue with:
//! - Deduplication: same key only exists once in queue
//! - Delayed enqueue: cross-resource requeue with coalescing via integrated DelayQueue
//! - Trigger chain: cascade path tracking with cycle detection
//! - Metrics: queue depth, adds, delayed-scheduled totals
//!
//! Key design decision: We don't track "processing" state. When a key is dequeued,
//! it's simply removed from pending. This allows new enqueue requests during processing
//! to succeed, ensuring updates are not lost (dirty requeue pattern).
//!
//! Note: Exponential backoff retry (`requeue_with_backoff`) is intentionally NOT implemented.
//! A later relevant event or successful source relist gives failed status writes another
//! opportunity, including when the relisted object's resourceVersion is unchanged.
//! This has no recovery deadline; a WATCH reconnect alone need not cause a relist.

use parking_lot::Mutex as StateMutex;
use smallvec::SmallVec;
use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex};
use tokio::time::sleep;

// ==================== Trigger Chain ====================

/// Single trigger source in the cascade chain
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TriggerSource {
    /// Resource kind that triggered this enqueue (e.g. "HTTPRoute", "Gateway")
    pub kind: &'static str,
    /// Resource key that triggered this enqueue (e.g. "default/my-route")
    pub key: String,
}

/// Trigger chain tracking cascade path (like X-Forwarded-For for requeue events).
///
/// Records the sequence of resources that caused cascading requeues.
/// Used for cycle detection: if the same (kind, key) pair appears too many times,
/// the cascade is terminated.
#[derive(Debug, Clone, Default)]
pub struct TriggerChain {
    /// Chain of trigger sources, from oldest to newest.
    /// SmallVec avoids heap allocation for typical chains (<=4 hops).
    pub sources: SmallVec<[TriggerSource; 4]>,
}

impl TriggerChain {
    pub fn new() -> Self {
        Self::default()
    }

    /// Extend chain with the current processor's info.
    /// Returns a new chain with the source appended.
    pub fn extend(&self, kind: &'static str, key: &str) -> Self {
        let mut new = self.clone();
        new.sources.push(TriggerSource {
            kind,
            key: key.to_string(),
        });
        new
    }

    /// Count how many times (kind, key) appears in the chain
    pub fn occurrence_count(&self, kind: &str, key: &str) -> usize {
        self.sources.iter().filter(|s| s.kind == kind && s.key == key).count()
    }

    /// Total cascade depth
    pub fn depth(&self) -> usize {
        self.sources.len()
    }

    /// Check if enqueueing target would exceed the cycle limit
    pub fn would_exceed_cycle_limit(&self, target_kind: &str, target_key: &str, max_cycles: usize) -> bool {
        self.occurrence_count(target_kind, target_key) >= max_cycles
    }
}

impl fmt::Display for TriggerChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, s) in self.sources.iter().enumerate() {
            if i > 0 {
                write!(f, " -> ")?;
            }
            write!(f, "{}/{}", s.kind, s.key)?;
        }
        Ok(())
    }
}

// ==================== Work Item ====================

/// Work item in the queue
#[derive(Debug, Clone)]
pub struct WorkItem {
    /// Resource key: "namespace/name" for namespaced, "name" for cluster-scoped
    pub key: String,
    /// Time when item was enqueued
    pub enqueue_time: Instant,
    /// Trigger chain for cascade tracking
    pub trigger_chain: TriggerChain,
}

impl WorkItem {
    /// Create a new work item (original event, empty chain)
    pub fn new(key: String) -> Self {
        Self {
            key,
            enqueue_time: Instant::now(),
            trigger_chain: TriggerChain::default(),
        }
    }
}

// ==================== Pending entry ====================

/// State stored alongside a pending key.
///
/// `chain` is the cascade history merged across all enqueue paths that converged
/// on this key while it was pending. `enqueue_time` is the time of the first
/// enqueue that caused the entry to be created.
#[derive(Debug, Clone)]
struct PendingEntry {
    enqueue_time: Instant,
    chain: TriggerChain,
}

// ==================== Delay Queue internals ====================

/// Item waiting in the delay heap
struct DelayedItem {
    key: String,
    chain: TriggerChain,
    ready_at: Instant,
}

impl PartialEq for DelayedItem {
    fn eq(&self, other: &Self) -> bool {
        self.ready_at == other.ready_at
    }
}

impl Eq for DelayedItem {}

impl PartialOrd for DelayedItem {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for DelayedItem {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        // Reverse ordering: earliest ready_at has highest priority (min-heap via BinaryHeap)
        other.ready_at.cmp(&self.ready_at)
    }
}

// ==================== Configuration ====================

/// Configuration for workqueue
#[derive(Debug, Clone)]
pub struct WorkqueueConfig {
    /// Default delay for cross-resource requeue coalescing
    pub default_requeue_delay: Duration,
    /// Maximum times a (kind, key) pair may appear in a trigger chain before the cascade is stopped
    pub max_trigger_cycles: usize,
    /// Maximum total depth of a trigger chain (safety net)
    pub max_trigger_depth: usize,
}

impl Default for WorkqueueConfig {
    fn default() -> Self {
        Self {
            default_requeue_delay: Duration::from_millis(100),
            max_trigger_cycles: 5,
            max_trigger_depth: 20,
        }
    }
}

// ==================== Metrics ====================

/// Metrics for workqueue monitoring
#[derive(Debug, Default)]
pub struct WorkqueueMetrics {
    /// Total number of items added to queue
    pub adds_total: AtomicU64,
    /// Number of items currently in queue (pending)
    pub depth: AtomicU64,
    /// Total number of delayed items scheduled
    pub delayed_total: AtomicU64,
}

impl WorkqueueMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn inc_adds(&self) {
        self.adds_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_depth(&self) {
        self.depth.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dec_depth(&self) {
        self.depth.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn get_depth(&self) -> u64 {
        self.depth.load(Ordering::Relaxed)
    }

    pub fn inc_delayed(&self) {
        self.delayed_total.fetch_add(1, Ordering::Relaxed);
    }
}

// ==================== Workqueue ====================

/// Generic workqueue for resource reconciliation
///
/// Each resource type should have its own workqueue instance.
/// This provides isolation between different resource types.
///
/// Design: We only track pending keys (not processing). When dequeue happens,
/// the key is removed from pending immediately. This allows new enqueue requests
/// during processing to succeed and be queued, ensuring dirty updates are not lost.
///
/// The integrated delay subsystem supports `enqueue_after` for cross-resource requeue
/// coalescing. Delayed items are held in a background task's priority queue and moved
/// to the ready queue when their delay expires.
///
/// **Requirement**: Must be constructed within a tokio runtime context (spawns a
/// background task for the delay loop).
pub struct Workqueue {
    name: String,
    ready: Arc<ReadyQueue>,
    rx: Mutex<mpsc::UnboundedReceiver<String>>,
    delay_tx: mpsc::UnboundedSender<DelayedItem>,
    config: WorkqueueConfig,
}

/// A key can have one notification in each stage. Removing the ready notification
/// leaves any independently scheduled retry in place.
#[derive(Default)]
struct QueuedKey {
    ready: Option<PendingEntry>,
    scheduled: bool,
}

#[derive(Default)]
struct QueueState {
    keys: HashMap<String, QueuedKey>,
    scheduled_depth: usize,
}

struct ReadyQueue {
    state: StateMutex<QueueState>,
    tx: mpsc::UnboundedSender<String>,
    metrics: Arc<WorkqueueMetrics>,
}

impl ReadyQueue {
    /// Commit membership and its notification together. A delayed promotion
    /// consumes its scheduled membership even when it collides with ready work.
    fn publish(&self, key: String, delayed_chain: Option<TriggerChain>) -> bool {
        let mut state = self.state.lock();
        let QueueState { keys, scheduled_depth } = &mut *state;
        let entry = keys.entry(key.clone()).or_default();
        if delayed_chain.is_some() {
            entry.scheduled = false;
            *scheduled_depth -= 1;
        }
        if let Some(pending) = &mut entry.ready {
            if let Some(chain) = delayed_chain {
                if chain.depth() > pending.chain.depth() {
                    pending.chain = chain;
                }
            }
            return false;
        }
        // The receiver also takes the state lock before consuming the entry.
        // A closed receiver cannot leave a phantom ready key behind.
        if let Err(err) = self.tx.send(key) {
            if !entry.scheduled {
                state.keys.remove(&err.0);
            }
            drop(state);
            tracing::debug!(component = "workqueue", "Ready channel closed");
            return false;
        }
        entry.ready = Some(PendingEntry {
            enqueue_time: Instant::now(),
            chain: delayed_chain.unwrap_or_default(),
        });
        self.metrics.inc_depth();
        self.metrics.inc_adds();
        true
    }
}

impl Workqueue {
    /// Construct a queue inside a Tokio runtime for its delay scheduler.
    pub fn new(name: &str, config: WorkqueueConfig) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (delay_tx, delay_rx) = mpsc::unbounded_channel();
        let ready = Arc::new(ReadyQueue {
            state: StateMutex::default(),
            tx,
            metrics: Arc::new(WorkqueueMetrics::new()),
        });
        tokio::spawn(Self::run_delay_loop(delay_rx, ready.clone()));
        Self {
            name: name.to_string(),
            ready,
            rx: Mutex::new(rx),
            delay_tx,
            config,
        }
    }

    pub fn with_defaults(name: &str) -> Self {
        Self::new(name, WorkqueueConfig::default())
    }

    async fn run_delay_loop(mut rx: mpsc::UnboundedReceiver<DelayedItem>, ready: Arc<ReadyQueue>) {
        let mut heap = BinaryHeap::<DelayedItem>::new();
        loop {
            if let Some(next) = heap.peek() {
                let delay = next.ready_at.saturating_duration_since(Instant::now());
                tokio::select! {
                    _ = sleep(delay) => {
                        let now = Instant::now();
                        while heap.peek().is_some_and(|item| item.ready_at <= now) {
                            tokio::task::consume_budget().await;
                            let item = heap.pop().expect("heap contained a due item");
                            ready.publish(item.key, Some(item.chain));
                        }
                    }
                    item = rx.recv() => match item {
                        Some(item) => heap.push(item),
                        None => return,
                    }
                }
            } else if let Some(item) = rx.recv().await {
                heap.push(item);
            } else {
                return;
            }
        }
    }

    /// Enqueue immediately, including updates to an item currently processing.
    pub async fn enqueue(&self, key: String) -> bool {
        // Let bulk producers yield before mutating membership or publishing.
        tokio::task::consume_budget().await;
        self.ready.publish(key, None)
    }

    /// Schedule at most one outstanding timer for this key.
    pub async fn enqueue_after(&self, key: String, delay: Duration, chain: TriggerChain) -> bool {
        tokio::task::consume_budget().await;
        let mut state = self.ready.state.lock();
        let entry = state.keys.entry(key.clone()).or_default();
        if entry.scheduled {
            return false;
        }
        let item = DelayedItem {
            key,
            chain,
            ready_at: Instant::now() + delay,
        };
        if let Err(err) = self.delay_tx.send(item) {
            if entry.ready.is_none() {
                state.keys.remove(&err.0.key);
            }
            drop(state);
            tracing::error!(queue = %self.name, "Failed to schedule delayed enqueue (delay channel closed)");
            return false;
        }
        entry.scheduled = true;
        state.scheduled_depth += 1;
        self.ready.metrics.inc_delayed();
        true
    }

    pub async fn dequeue(&self) -> Option<WorkItem> {
        let key = self.rx.lock().await.recv().await?;
        let mut state = self.ready.state.lock();
        let entry = state.keys.get_mut(&key).expect("ready notification has a queued key");
        let pending = entry.ready.take().expect("ready notification has a pending entry");
        if !entry.scheduled {
            state.keys.remove(&key);
        }
        self.ready.metrics.dec_depth();
        Some(WorkItem {
            key,
            enqueue_time: pending.enqueue_time,
            trigger_chain: pending.chain,
        })
    }

    /// Distinct keys waiting in either stage, including delayed-only work.
    pub fn backlog(&self) -> usize {
        self.ready.state.lock().keys.len()
    }

    /// Sample the union and both independently deduplicated stages at one instant.
    pub(crate) fn depths(&self) -> (usize, u64, usize) {
        let state = self.ready.state.lock();
        (state.keys.len(), self.ready.metrics.get_depth(), state.scheduled_depth)
    }

    /// Mark an item as done (successfully processed).
    ///
    /// No-op since processing state is not tracked; kept for API compatibility and logging.
    pub fn done(&self, key: &str) {
        tracing::debug!(
            queue = %self.name,
            key = %key,
            "Item processing done"
        );
    }

    /// Get current queue depth (items waiting to be processed)
    pub fn len(&self) -> usize {
        self.ready.metrics.get_depth() as usize
    }

    /// Check if queue is empty
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Get the configuration
    pub fn config(&self) -> &WorkqueueConfig {
        &self.config
    }
}

// Unit tests for this module live in `tests/unit/conf_mgr/sync_runtime/workqueue_test.rs`.
#[cfg(test)]
#[path = "../../../tests/unit/conf_mgr/sync_runtime/workqueue_test.rs"]
mod tests;
