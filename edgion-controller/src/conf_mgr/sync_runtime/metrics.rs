//! Sync Runtime metrics
//!
//! Metrics for monitoring sync runtime performance:
//! - Initial sync duration
//! - Active controllers count
//! - Leader election status
//! - Configuration generation notifications

use crate::conf_mgr::{CenterLifeCycle, ConfMgr, ProcessorRegistry};
use edgion_common::observe::metrics_facade::{
    fixed_counter, fixed_gauge, FixedCounter as Counter, FixedGauge as Gauge,
};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Instant;

/// Metric names as constants
pub mod names {
    /// Distinct resource keys with ready or scheduled work (with label: kind).
    pub const WORKQUEUE_BACKLOG: &str = "edgion_controller_workqueue_backlog";
    pub const WORKQUEUE_DEPTH: &str = "edgion_controller_workqueue_depth";
    /// Whether the current configuration center is ready to serve.
    pub const SYNC_READY: &str = "edgion_controller_sync_ready";
    /// Panics in required configuration resource tasks across all center backends.
    pub const RESOURCE_TASK_PANICS_TOTAL: &str = "edgion_controller_resource_task_panics_total";
    /// Last initial sync duration in seconds (with labels: kind)
    pub const INIT_SYNC_DURATION: &str = "edgion_controller_init_sync_duration_seconds_last";
    /// Number of active resource controllers
    pub const ACTIVE_CONTROLLERS: &str = "edgion_controller_active";
    /// Total resources watched (with labels: kind)
    pub const RESOURCES_WATCHED: &str = "edgion_controller_resources_watched";
    /// Leader election status (1 = leader, 0 = standby)
    pub const LEADER_STATUS: &str = "edgion_controller_leader";
    /// Total leadership transitions (elected or demoted). A double-leader bug or
    /// a flapping election is invisible on the boolean gauge and obvious in this
    /// transition rate (spec §9).
    pub const LEADER_TRANSITIONS_TOTAL: &str = "edgion_controller_leader_transitions_total";
    /// Total client notifications sent for reload
    pub const RELOAD_CLIENT_NOTIFICATIONS: &str = "edgion_controller_reload_client_notifications_total";
    /// Total status writes (with labels: kind, backend, result)
    pub const STATUS_WRITES_TOTAL: &str = "edgion_controller_status_writes_total";
    /// Total status writes skipped by semantic diff (with labels: kind)
    pub const STATUS_WRITES_SKIPPED_TOTAL: &str = "edgion_controller_status_writes_skipped_total";
    /// Total Apply events received during init phase (unexpected; with labels: kind)
    ///
    /// In normal operation this counter should stay at zero. A non-zero value
    /// indicates the kube-rs watcher stream sent an Apply before InitDone, which
    /// is treated as an InitApply with a warning log. Monitor this in production
    /// to detect watcher stream ordering anomalies.
    pub const UNEXPECTED_APPLY_DURING_INIT_TOTAL: &str = "edgion_controller_unexpected_apply_during_init_total";
    /// Leader-job worker liveness (1 = running, 0 = stopped or dead;
    /// label: leader_job = acme | conf_sync_rotation | credential_manager).
    /// The label is deliberately NOT `job`: Prometheus reserves `job` as a
    /// target label and would rename an exported one to `exported_job`,
    /// breaking any alert written against the documented name.
    pub const LEADER_JOB_ALIVE: &str = "edgion_controller_leader_job_alive";
}

struct KindQueueGauges {
    backlog: Gauge,
    ready: Gauge,
    delayed: Gauge,
}

impl KindQueueGauges {
    fn new(kind: &'static str) -> Self {
        Self {
            backlog: fixed_gauge!(names::WORKQUEUE_BACKLOG, "kind" => kind),
            ready: fixed_gauge!(names::WORKQUEUE_DEPTH, "kind" => kind, "stage" => "ready"),
            delayed: fixed_gauge!(names::WORKQUEUE_DEPTH, "kind" => kind, "stage" => "delayed"),
        }
    }

    fn set(&self, (backlog, ready, delayed): (usize, u64, usize)) {
        self.backlog.set(backlog as f64);
        self.ready.set(ready as f64);
        self.delayed.set(delayed as f64);
    }
}

struct WorkqueueGauges {
    backlog: HashMap<&'static str, KindQueueGauges>,
    ready: Gauge,
}

impl WorkqueueGauges {
    fn new(has_election: bool) -> Self {
        Self {
            backlog: HashMap::new(),
            ready: fixed_gauge!(names::SYNC_READY, "leader_election" => if has_election { "enabled" } else { "disabled" }),
        }
    }

    fn sample(&mut self, registry: &ProcessorRegistry, ready: bool) {
        self.ready.set(f64::from(ready));
        for info in edgion_resources::resource::ALL_RESOURCE_INFOS {
            let kind = info.kind.as_str();
            if let Some(processor) = registry.get(kind) {
                self.backlog
                    .entry(kind)
                    .or_insert_with(|| KindQueueGauges::new(kind))
                    .set(processor.workqueue().depths());
            } else if let Some(gauge) = self.backlog.get(kind) {
                // Fixed series survive a registry reset or kind removal.
                gauge.set((0, 0, 0));
            }
        }
    }
}

pub(crate) fn sample_workqueue_metrics(conf_mgr: &ConfMgr) {
    static GAUGES: std::sync::OnceLock<parking_lot::Mutex<WorkqueueGauges>> = std::sync::OnceLock::new();
    // Read live state only after taking the lock so older scrapes cannot
    // overwrite samples from a newer controller run.
    let mut gauges = GAUGES
        .get_or_init(|| parking_lot::Mutex::new(WorkqueueGauges::new(conf_mgr.leader_signal().is_some())))
        .lock();
    gauges.sample(&conf_mgr.runtime().processor_registry, conf_mgr.is_ready());
}

/// Global controller metrics singleton
static CONTROLLER_METRICS: LazyLock<ControllerMetrics> = LazyLock::new(ControllerMetrics::new);

/// Get the global controller metrics instance
pub fn controller_metrics() -> &'static ControllerMetrics {
    &CONTROLLER_METRICS
}

/// Gauge handle for one leader job's liveness series.
///
/// Write discipline (see the wedge-recovery design spec): 1 is written by the
/// start path; 0 on orderly stop is written by each service's `stop_*` fn,
/// gated on a handle actually being taken; 0 on unexpected death is written by
/// the supervision observer only while holding the service's own lock with the
/// generation confirmed current. An ungated write can wedge the series for a
/// live worker (drain-based stops outlive the stop call) or mint a permanent
/// 0-series for a job that never started.
pub fn leader_job_gauge(job: &'static str) -> Gauge {
    fixed_gauge!(names::LEADER_JOB_ALIVE, "leader_job" => job)
}

/// Controller metrics collection
pub struct ControllerMetrics {
    /// Number of active controllers
    active_controllers: Gauge,
    /// Leader status
    leader_status: Gauge,
    /// Leadership transitions (elected / demoted)
    leader_transitions: Counter,
}

/// Owns one active-controller contribution for the lifetime of its run future.
#[must_use = "hold the guard until controller cleanup finishes"]
pub(crate) struct ActiveController<'a>(&'a ControllerMetrics);

impl Drop for ActiveController<'_> {
    fn drop(&mut self) {
        self.0.active_controllers.decrement(1.0);
    }
}

impl ControllerMetrics {
    fn new() -> Self {
        Self {
            active_controllers: fixed_gauge!(names::ACTIVE_CONTROLLERS),
            leader_status: fixed_gauge!(names::LEADER_STATUS),
            leader_transitions: fixed_counter!(names::LEADER_TRANSITIONS_TOTAL),
        }
    }

    /// Count a controller until its run scope returns, unwinds, or is dropped.
    pub(crate) fn active_controller(&self) -> ActiveController<'_> {
        self.active_controllers.increment(1.0);
        ActiveController(self)
    }

    /// Set leader status (1.0 = leader, 0.0 = standby)
    pub fn set_leader(&self, is_leader: bool) {
        self.leader_status.set(if is_leader { 1.0 } else { 0.0 });
    }

    /// Record one leadership transition (elected or demoted).
    pub fn inc_leader_transitions(&self) {
        self.leader_transitions.increment(1);
    }
}

/// Per-resource-kind metrics for init sync
pub struct ResourceMetrics {
    init_sync_duration: Gauge,
    resources_watched: Gauge,
}

impl ResourceMetrics {
    /// Create metrics for a specific resource kind
    pub fn new(kind: &'static str) -> Self {
        Self {
            init_sync_duration: fixed_gauge!(names::INIT_SYNC_DURATION, "kind" => kind),
            resources_watched: fixed_gauge!(names::RESOURCES_WATCHED, "kind" => kind),
        }
    }

    /// Record initial sync duration
    #[inline]
    pub fn init_sync_complete(&self, duration_secs: f64) {
        self.init_sync_duration.set(duration_secs);
    }

    /// Update the count of watched resources
    #[inline]
    pub fn set_resources_watched(&self, count: usize) {
        self.resources_watched.set(count as f64);
    }
}

/// RAII guard for measuring init sync duration
pub struct InitSyncTimer {
    start: Instant,
    metrics: ResourceMetrics,
}

impl InitSyncTimer {
    /// Start a new init sync timer
    pub fn start(kind: &'static str) -> Self {
        Self {
            start: Instant::now(),
            metrics: ResourceMetrics::new(kind),
        }
    }

    /// Complete and record duration, also set resources watched count
    pub fn complete(self, resources_count: usize) -> f64 {
        let duration = Instant::now().saturating_duration_since(self.start).as_secs_f64();
        self.metrics.init_sync_complete(duration);
        self.metrics.set_resources_watched(resources_count);
        duration
    }
}

// ==================== Reload Metrics ====================

/// Global reload metrics singleton
static RELOAD_METRICS: LazyLock<ReloadMetrics> = LazyLock::new(ReloadMetrics::new);

/// Get the global reload metrics instance
pub fn reload_metrics() -> &'static ReloadMetrics {
    &RELOAD_METRICS
}

/// Notifications when the configuration server generation changes
pub struct ReloadMetrics {
    /// Total client notifications sent
    client_notifications: Counter,
}

impl ReloadMetrics {
    fn new() -> Self {
        Self {
            client_notifications: fixed_counter!(names::RELOAD_CLIENT_NOTIFICATIONS),
        }
    }

    /// Record a client notification sent
    #[inline]
    pub fn client_notified(&self) {
        self.client_notifications.increment(1);
    }
}

// ==================== Status Write Metrics ====================

/// Record a successful status write (Kubernetes, FileSystem, or etcd).
///
/// Labels: `kind` (resource kind), `backend` ("kubernetes", "filesystem", or "etcd").
#[inline]
pub fn record_status_write(kind: &str, backend: &str) {
    fixed_counter!(names::STATUS_WRITES_TOTAL, "kind" => kind.to_string(), "backend" => backend.to_string(), "result" => "success").increment(1);
}

/// Record a failed status write.
#[inline]
pub fn record_status_write_error(kind: &str, backend: &str) {
    fixed_counter!(names::STATUS_WRITES_TOTAL, "kind" => kind.to_string(), "backend" => backend.to_string(), "result" => "error").increment(1);
}

/// Record a status write that was skipped because semantic diff detected
/// no meaningful change.
#[inline]
pub fn record_status_write_skipped(kind: &str) {
    fixed_counter!(names::STATUS_WRITES_SKIPPED_TOTAL, "kind" => kind.to_string()).increment(1);
}

#[cfg(test)]
#[path = "../../../tests/unit/conf_mgr/sync_runtime/metrics_test.rs"]
mod tests;
