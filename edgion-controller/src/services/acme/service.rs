//! ACME Service - Background orchestrator for certificate issuance and renewal
//!
//! The AcmeService is the central coordinator that:
//! 1. Receives notifications from EdgionAcmeHandler when resources change
//! 2. Drives the full ACME flow (account → order → challenge → certificate)
//! 3. Creates/updates K8s Secrets with issued certificates
//! 4. Creates/updates EdgionTls resources for Gateway TLS termination
//! 5. Publishes HTTP-01 challenge tokens on `status.activeChallenges`
//!    (propagated to Gateway via gRPC)
//! 6. Schedules periodic renewal checks
//!
//! ## Design
//!
//! - Global singleton via `Mutex<Option<...>>` + `mpsc::channel` (re-initializable)
//! - In-memory tracking of in-flight operations (prevents duplicate processing)
//! - K8s CRD as the source of truth (status, account); active challenges live
//!   on `status.activeChallenges` written via the `/status` subresource
//! - Account credentials persisted in a dedicated K8s Secret

use futures::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::ByteString;
use kube::api::{Api, Patch, PatchParams};
use kube::core::{ApiResource, DynamicObject};
use kube::Client;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use zeroize::Zeroizing;

use super::acme_client::{AcmeCertificateResult, AcmeClient, AcmeOperationGuard, Http01ActivationInFlight};
use super::readiness::{wait_for_readiness, ChallengeGuard};
use super::secret_io::{
    account_credentials_from_json, create_account_secret, extract_account_json_string,
    patch_account_key_into_existing_secret, EDGION_IO_ACME_RESOURCE,
};
use super::validate_secret_references;
use crate::conf_mgr::sync_runtime::resource_processor::handlers::route_utils::{
    resolve_acme_listener_attachments, AcmeGatewayRefError,
};
use crate::conf_mgr::sync_runtime::resource_processor::status_ownership::acme_is_owned;
use crate::conf_mgr::{ControllerRuntime, LeaderFence, LeaderFenceValidation, LeaderHandle};
use edgion_common::time::{format_rfc3339, now_rfc3339, parse_rfc3339_deadline};
use edgion_resources::constants::{annotations::edgion::ACME_RESOURCE_UID, labels::managed_by};
use edgion_resources::duration::parse_duration;
use edgion_resources::resources::common::RouteListenerAttachment;
use edgion_resources::resources::edgion_acme::{
    AcmeCertPhase, AcmeSchedulerStatus, ActiveHttpChallenge, EdgionAcme, EdgionAcmeStatus,
    MAX_ACME_RESOLVED_ATTACHMENTS,
};
use edgion_resources::resources::edgion_tls::EdgionTls;
use edgion_resources::resources::refs::acme_fields::AcmeRefs;

// ============================================================================
// Global singleton (re-initializable for controller re-election)
// ============================================================================

static ACME_SERVICE: Mutex<Option<AcmeServiceHandle>> = Mutex::new(None);

/// Monotonic generation counter. Each `start_acme_service()` allocates a fresh
/// generation so that detached timers and the startup scan spawned by an older
/// generation can detect a service restart and no-op instead of injecting stale
/// work into (or holding resources for) the new generation. Starts at 0; the
/// first running generation is 1, so a value of 0 never identifies a live timer.
static ACME_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Handle to send commands to the ACME service
struct AcmeServiceHandle {
    tx: mpsc::Sender<AcmeCommand>,
    /// Generation that owns this handle (see `ACME_GENERATION`).
    generation: u64,
    cancel: CancellationToken,
}

/// Commands that can be sent to the ACME service
#[derive(Debug)]
enum AcmeCommand {
    /// An EdgionAcme resource was created or updated
    ResourceChanged { key: String },
    /// An operator explicitly requested a retry and retry-budget reset.
    AdminTrigger { key: String },
    /// Startup recovery must not reset the persisted retry budget.
    StartupCheck { key: String },
}

/// Initialize and start the global ACME service.
///
/// Called during controller startup (after caches are ready).
/// Must call `stop_acme_service()` before calling this again (e.g. on re-election).
///
/// On startup, the service scans EdgionAcme resources in the configured watch
/// namespaces to recover renewal timers that were lost during controller restart.
pub fn start_acme_service(
    client: Client,
    watch_namespaces: Vec<String>,
    runtime: Arc<ControllerRuntime>,
    leader: LeaderHandle,
) {
    let mut guard = ACME_SERVICE.lock();
    if guard.is_some() {
        tracing::warn!(
            component = "acme_service",
            "ACME service already running, call stop_acme_service() first"
        );
        return;
    }

    // Allocate a fresh generation for this service instance so the startup
    // scan can recognize a later restart and no-op.
    let generation = ACME_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

    let (tx, rx) = mpsc::channel::<AcmeCommand>(256);
    let cancel = CancellationToken::new();
    *guard = Some(AcmeServiceHandle {
        tx,
        generation,
        cancel: cancel.clone(),
    });
    drop(guard); // Release lock before spawning tasks

    let startup_cancel = cancel.clone();
    let service = AcmeServiceWorker::new(client.clone(), runtime, leader, generation, cancel);
    let worker_handle = tokio::spawn(async move {
        service.run(rx).await;
    });
    crate::conf_mgr::sync_runtime::metrics::leader_job_gauge("acme").set(1.0);
    crate::services::supervision::observe_worker("acme", worker_handle, move || {
        // Lock + generation check + gauge write are one critical section: a
        // check-then-write outside the lock could interleave with a full
        // stop+start and zero the NEW generation's series.
        let guard = ACME_SERVICE.lock();
        let current = guard.as_ref().map(|h| h.generation) == Some(generation);
        if current {
            crate::conf_mgr::sync_runtime::metrics::leader_job_gauge("acme").set(0.0);
        }
        current
    });

    // Spawn startup scan: re-schedule renewal checks for all existing EdgionAcme resources.
    // This recovers timers lost during controller restart.
    let startup_client = client;
    tokio::spawn(async move {
        // Wait a bit for processors to finish initial sync.
        if startup_cancel
            .run_until_cancelled(tokio::time::sleep(Duration::from_secs(10)))
            .await
            .is_none()
        {
            return;
        }
        // Skip if this generation's service has already been stopped/replaced,
        // so a stale startup scan cannot enqueue into a later generation.
        if current_generation() != generation {
            tracing::debug!(
                component = "acme_service",
                generation = generation,
                "Skipping startup scan: ACME service generation changed"
            );
            return;
        }
        while current_generation() == generation && !startup_cancel.is_cancelled() {
            if scan_all_acme_resources(startup_client.clone(), &watch_namespaces, generation).await {
                break;
            }
            if startup_cancel
                .run_until_cancelled(tokio::time::sleep(CONTROL_PLANE_RECHECK_DELAY))
                .await
                .is_none()
            {
                break;
            }
        }
    });

    tracing::info!(
        component = "acme_service",
        generation = generation,
        "ACME service started"
    );
}

/// Stop the global ACME service.
///
/// Called alongside `ControllerRuntime::reset()` when the controller
/// shuts down or loses leadership. Dropping the `Sender` causes the worker's
/// `recv()` to return `None`, making it exit its event loop cleanly.
///
/// The service cancellation token stops the actor, its jobs, and the delayed
/// startup scan. The generation guard additionally prevents stale startup work
/// from enqueueing into a later service instance.
///
/// After this call, `start_acme_service()` can be called again on re-election.
pub fn stop_acme_service() {
    let mut guard = ACME_SERVICE.lock();
    if let Some(handle) = guard.take() {
        handle.cancel.cancel();
        crate::conf_mgr::sync_runtime::metrics::leader_job_gauge("acme").set(0.0);
        tracing::info!(component = "acme_service", "ACME service stopped");
    }
    // Dropping the AcmeServiceHandle drops the mpsc::Sender, which closes
    // the channel. The worker loop will observe `recv() => None` and exit.
}

/// Startup scan: enumerate EdgionAcme resources in the configured namespaces and
/// enqueue a `StartupCheck` command for each one.
///
/// This ensures that:
/// - `Ready` certs get their renewal timers re-established
/// - `Pending`/`Failed` certs get retried
/// - Nothing is silently forgotten after a controller restart
async fn scan_all_acme_resources(client: Client, watch_namespaces: &[String], generation: u64) -> bool {
    use kube::api::ListParams;

    tracing::info!(component = "acme_service", "Starting full scan of EdgionAcme resources");

    let result = list_acme_resources(client, watch_namespaces, &ListParams::default()).await;

    match result {
        Ok(items) => {
            let count = items.len();
            for acme in items {
                let ns = acme.metadata.namespace.as_deref().unwrap_or("default");
                let name = acme.metadata.name.as_deref().unwrap_or_default();
                let key = format!("{}/{}", ns, name);
                if let Some(tx) = get_sender_for_generation(generation) {
                    let _ = tx.send(AcmeCommand::StartupCheck { key }).await;
                }
            }
            tracing::info!(
                component = "acme_service",
                count = count,
                "Startup scan complete, triggered check for all EdgionAcme resources"
            );
            true
        }
        Err(e) => {
            tracing::error!(
                component = "acme_service",
                error = %e,
                "Failed to list EdgionAcme resources during startup scan"
            );
            false
        }
    }
}

async fn list_acme_resources(
    client: Client,
    watch_namespaces: &[String],
    params: &kube::api::ListParams,
) -> std::result::Result<Vec<EdgionAcme>, kube::Error> {
    if watch_namespaces.is_empty() {
        return Ok(Api::<EdgionAcme>::all(client).list(params).await?.items);
    }

    let mut items = Vec::new();
    for namespace in watch_namespaces {
        items.extend(
            Api::<EdgionAcme>::namespaced(client.clone(), namespace)
                .list(params)
                .await?
                .items,
        );
    }
    Ok(items)
}

/// Clone the current sender from the global handle.
/// Returns `None` if the ACME service has not been started.
fn get_sender() -> Option<mpsc::Sender<AcmeCommand>> {
    let guard = ACME_SERVICE.lock();
    guard.as_ref().map(|h| h.tx.clone())
}

/// Clone the current sender only if the running service still belongs to
/// `generation`. Detached timers capture the generation that scheduled them and
/// use this so a timer left over from an older service instance cannot enqueue
/// into a newer one after a stop/start (leadership flap, shutdown, re-election).
fn get_sender_for_generation(generation: u64) -> Option<mpsc::Sender<AcmeCommand>> {
    let guard = ACME_SERVICE.lock();
    guard
        .as_ref()
        .filter(|h| h.generation == generation)
        .map(|h| h.tx.clone())
}

/// Generation of the currently running service, or 0 when none is running.
fn current_generation() -> u64 {
    ACME_SERVICE.lock().as_ref().map(|h| h.generation).unwrap_or(0)
}

/// Notify the ACME service that a resource has changed.
///
/// Called by the EdgionAcme handler after a relevant publication or on delete.
/// If the bounded ACME command channel is full, the handler waits for capacity
/// to preserve the notification. The send has no deadline. `get_sender()`
/// releases the service lock before the wait.
///
/// Returns `true` if the command was enqueued, `false` if the ACME service is
/// not running (no sender) or the channel was closed.
pub async fn notify_resource_changed(key: String) -> bool {
    let Some(tx) = get_sender() else {
        return false;
    };
    match tx.send(AcmeCommand::ResourceChanged { key: key.clone() }).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                component = "acme_service",
                key = %key,
                error = %e,
                "Failed to notify ACME service (channel closed)"
            );
            false
        }
    }
}

/// Explicitly request an ACME retry and reset the retry budget for the current
/// resource generation.
pub async fn trigger_resource(key: String) -> bool {
    let Some(tx) = get_sender() else {
        return false;
    };
    match tx.send(AcmeCommand::AdminTrigger { key: key.clone() }).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                component = "acme_service",
                key = %key,
                error = %error,
                "Failed to trigger ACME service (channel closed)"
            );
            false
        }
    }
}

// ============================================================================
// Retry policy constants
// ============================================================================

/// Bound first issuance per generation. Renewals limit the delay instead.
const MAX_INITIAL_ATTEMPTS: u32 = 5;
const MAX_RENEWAL_DELAY: Duration = Duration::from_secs(24 * 3600);
const MIN_RENEWAL_DELAY: Duration = Duration::from_secs(5 * 60);

/// Short convergence delay for raw-object and processed-cache publication skew.
const ELIGIBILITY_RECHECK_DELAY: Duration = Duration::from_secs(1);

/// Retry delay for Kubernetes/Lease reads whose outcome is unknown.
const CONTROL_PLANE_RECHECK_DELAY: Duration = Duration::from_secs(5);

/// Compute base * 4^attempt without wrapping even after a long outage.
fn exponential_backoff(base: Duration, attempt: u32) -> Duration {
    base.saturating_mul(4u32.saturating_pow(attempt))
}

/// Parse a GEP-2257 duration field from the CR spec, falling back to the
/// documented default when the string is invalid. Handler validation rejects
/// invalid durations at admission; this guards the lenient-admission path
/// where an unvalidated CR can still reach the service.
fn spec_duration_or(value: &str, field: &'static str, default: Duration) -> Duration {
    parse_duration(value).unwrap_or_else(|e| {
        tracing::warn!(
            component = "acme_service",
            field = field,
            value = %value,
            error = %e,
            "Invalid GEP-2257 duration in EdgionAcme spec; using default"
        );
        default
    })
}

// ============================================================================
// ACME Service Worker
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerKind {
    Resource,
    Admin,
    Startup,
    Renewal,
    Retry,
    Eligibility,
}

impl TriggerKind {
    fn resets_retry_budget(self) -> bool {
        matches!(self, Self::Admin)
    }
}

#[derive(Default)]
struct ResourceSchedule {
    busy: bool,
    active_cancel: Option<CancellationToken>,
    active_attempt_id: Option<String>,
    certificate_issued: Option<Arc<AtomicBool>>,
    pending: Option<TriggerKind>,
    deadline: Option<(Instant, TriggerKind)>,
}

impl ResourceSchedule {
    fn merge_pending(&mut self, trigger: TriggerKind) {
        if trigger == TriggerKind::Admin || self.pending.is_none() {
            self.pending = Some(trigger);
        }
    }

    fn set_deadline(&mut self, delay: Duration, trigger: TriggerKind) {
        let candidate = Instant::now() + delay;
        if self
            .deadline
            .is_none_or(|(current, _)| candidate < current || trigger == TriggerKind::Admin)
        {
            self.deadline = Some((candidate, trigger));
        }
    }
}

struct AttemptPlan {
    attempt: AcmeAttempt,
    renewal_expiry: Option<DateTime<Utc>>,
    attempts_used: u32,
}

impl AttemptPlan {
    fn retry_delay(&self) -> Option<Duration> {
        let base = spec_duration_or(
            &self.attempt.acme.spec.renewal.fail_backoff,
            "failBackoff",
            MIN_RENEWAL_DELAY,
        );
        let delay = exponential_backoff(base, self.attempts_used.saturating_sub(1));
        let Some(expiry) = self.renewal_expiry else {
            return (self.attempts_used < MAX_INITIAL_ATTEMPTS).then_some(delay);
        };
        // Leave time for another try before expiry. Once expired, resume normal capped backoff.
        let remaining = (expiry - Utc::now()).to_std().ok();
        let delay = remaining.map_or(delay, |left| delay.min(left / 2));
        Some(delay.clamp(MIN_RENEWAL_DELAY, MAX_RENEWAL_DELAY))
    }
}

enum CheckOutcome {
    Deleted,
    Idle,
    Recheck(Duration, TriggerKind),
    Wait(Duration, TriggerKind),
    Start(Box<AttemptPlan>),
}

enum AttemptOutcome {
    Success(Duration),
    Failed(Option<Duration>),
    Retired,
}

enum WorkerJobResult {
    Checked {
        key: String,
        outcome: CheckOutcome,
    },
    AttemptFinished {
        key: String,
        attempt_id: String,
        outcome: AttemptOutcome,
    },
}

type WorkerJob = Pin<Box<dyn Future<Output = WorkerJobResult> + Send>>;

/// The background scheduler. It alone owns per-resource scheduling state;
/// Kubernetes and CA work runs in `jobs` and reports typed completions back.
struct AcmeServiceWorker {
    client: Client,
    runtime: Arc<ControllerRuntime>,
    leader: Option<LeaderHandle>,
    generation: u64,
    cancel: CancellationToken,
    schedules: HashMap<String, ResourceSchedule>,
    jobs: FuturesUnordered<WorkerJob>,
}

impl AcmeServiceWorker {
    fn new(
        client: Client,
        runtime: Arc<ControllerRuntime>,
        leader: LeaderHandle,
        generation: u64,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            client,
            runtime,
            leader: Some(leader),
            generation,
            cancel,
            schedules: HashMap::new(),
            jobs: FuturesUnordered::new(),
        }
    }

    async fn run(mut self, mut rx: mpsc::Receiver<AcmeCommand>) {
        tracing::info!(component = "acme_service", "Worker started, waiting for commands");

        loop {
            let deadline = self
                .schedules
                .values()
                .filter_map(|state| state.deadline.map(|(deadline, _)| deadline))
                .min()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(365 * 24 * 3600));
            tokio::select! {
                _ = self.cancel.cancelled() => break,
                command = rx.recv() => {
                    let Some(command) = command else { break };
                    let (key, trigger) = match command {
                        AcmeCommand::ResourceChanged { key } => (key, TriggerKind::Resource),
                        AcmeCommand::AdminTrigger { key } => (key, TriggerKind::Admin),
                        AcmeCommand::StartupCheck { key } => (key, TriggerKind::Startup),
                    };
                    self.enqueue_check(key, trigger);
                }
                Some(result) = self.jobs.next(), if !self.jobs.is_empty() => {
                    self.handle_job_result(result);
                }
                _ = tokio::time::sleep_until(deadline) => {
                    self.fire_due_deadlines();
                }
            }
        }

        tracing::info!(component = "acme_service", "Worker stopped");
    }

    fn enqueue_check(&mut self, key: String, trigger: TriggerKind) {
        let state = self.schedules.entry(key.clone()).or_default();
        let cancel_active = trigger == TriggerKind::Resource;
        let trigger = claim_trigger(state, trigger);
        if state.busy {
            if cancel_active
                && !state
                    .certificate_issued
                    .as_ref()
                    .is_some_and(|issued| issued.load(Ordering::Acquire))
            {
                if let Some(cancel) = &state.active_cancel {
                    cancel.cancel();
                }
            }
            state.merge_pending(trigger);
            return;
        }
        state.busy = true;
        let client = self.client.clone();
        let runtime = self.runtime.clone();
        let leader = self.leader.clone();
        let generation = self.generation;
        let cancel = self.cancel.child_token();
        state.active_cancel = Some(cancel.clone());
        self.jobs.push(Box::pin(async move {
            let outcome = check_resource(client, runtime, leader, generation, cancel, &key, trigger).await;
            WorkerJobResult::Checked { key, outcome }
        }));
    }

    fn handle_job_result(&mut self, result: WorkerJobResult) {
        match result {
            WorkerJobResult::Checked { key, outcome } => match outcome {
                CheckOutcome::Start(plan) => {
                    let attempt_id = plan.attempt.attempt_id.clone();
                    let state = self.schedules.entry(key.clone()).or_default();
                    state.active_cancel = Some(plan.attempt.cancel.clone());
                    state.active_attempt_id = Some(attempt_id.clone());
                    state.certificate_issued = Some(plan.attempt.certificate_issued.clone());
                    self.jobs.push(Box::pin(async move {
                        let outcome = run_attempt(&plan).await;
                        WorkerJobResult::AttemptFinished {
                            key,
                            attempt_id,
                            outcome,
                        }
                    }));
                }
                outcome => self.finish_key(key, outcome),
            },
            WorkerJobResult::AttemptFinished {
                key,
                attempt_id,
                outcome,
            } => {
                let state = self.schedules.entry(key.clone()).or_default();
                if state.active_attempt_id.as_deref() != Some(attempt_id.as_str()) {
                    tracing::warn!(component = "acme_service", key = %key, attempt_id = %attempt_id,
                        "Ignoring stale ACME attempt completion");
                    return;
                }
                state.busy = false;
                state.active_cancel = None;
                state.active_attempt_id = None;
                state.certificate_issued = None;
                match outcome {
                    AttemptOutcome::Success(delay) => state.set_deadline(delay, TriggerKind::Renewal),
                    AttemptOutcome::Failed(Some(delay)) => state.set_deadline(delay, TriggerKind::Retry),
                    AttemptOutcome::Failed(None) => {}
                    AttemptOutcome::Retired => state.set_deadline(ELIGIBILITY_RECHECK_DELAY, TriggerKind::Eligibility),
                }
                tracing::debug!(component = "acme_service", key = %key, attempt_id = %attempt_id, "ACME attempt settled");
                self.start_pending(key);
            }
        }
    }

    fn finish_key(&mut self, key: String, outcome: CheckOutcome) {
        if matches!(outcome, CheckOutcome::Deleted) {
            let pending = take_deleted_pending(&mut self.schedules, &key);
            if let Some(trigger) = pending {
                self.enqueue_check(key, trigger);
            }
            return;
        }
        let state = self.schedules.entry(key.clone()).or_default();
        state.busy = false;
        state.active_cancel = None;
        state.active_attempt_id = None;
        state.certificate_issued = None;
        match outcome {
            CheckOutcome::Recheck(delay, trigger) => state.set_deadline(delay, trigger),
            CheckOutcome::Wait(delay, trigger) => state.set_deadline(delay, trigger),
            CheckOutcome::Deleted | CheckOutcome::Idle | CheckOutcome::Start(_) => {}
        }
        self.start_pending(key);
    }

    fn start_pending(&mut self, key: String) {
        let pending = self.schedules.get_mut(&key).and_then(|state| state.pending.take());
        if let Some(trigger) = pending {
            self.enqueue_check(key, trigger);
        }
    }

    fn fire_due_deadlines(&mut self) {
        let now = Instant::now();
        let due: Vec<_> = self
            .schedules
            .iter_mut()
            .filter_map(|(key, state)| {
                state
                    .deadline
                    .filter(|(deadline, _)| *deadline <= now)
                    .map(|(_, trigger)| {
                        state.deadline = None;
                        (key.clone(), trigger)
                    })
            })
            .collect();
        for (key, trigger) in due {
            self.enqueue_check(key, trigger);
        }
    }
}

fn claim_trigger(state: &mut ResourceSchedule, incoming: TriggerKind) -> TriggerKind {
    let scheduled = state.deadline.take().map(|(_, trigger)| trigger);
    if incoming == TriggerKind::Admin || scheduled == Some(TriggerKind::Admin) {
        TriggerKind::Admin
    } else {
        incoming
    }
}

fn take_deleted_pending(schedules: &mut HashMap<String, ResourceSchedule>, key: &str) -> Option<TriggerKind> {
    schedules.remove(key).and_then(|state| state.pending)
}

async fn check_resource(
    client: Client,
    runtime: Arc<ControllerRuntime>,
    leader: Option<LeaderHandle>,
    generation: u64,
    cancel: CancellationToken,
    key: &str,
    trigger: TriggerKind,
) -> CheckOutcome {
    let (namespace, name) = parse_resource_key(key);
    let api: Api<EdgionAcme> = Api::namespaced(client.clone(), &namespace);
    let acme = match api.get(&name).await {
        Ok(acme) => acme,
        Err(kube::Error::Api(response)) if response.code == 404 => return CheckOutcome::Deleted,
        Err(error) => {
            tracing::warn!(
                component = "acme_service",
                key = %key,
                error = %error,
                "Cannot read EdgionAcme; retaining scheduler state for retry"
            );
            return CheckOutcome::Recheck(CONTROL_PLANE_RECHECK_DELAY, trigger);
        }
    };
    if acme.metadata.deletion_timestamp.is_some() {
        return CheckOutcome::Deleted;
    }
    let serving_attachments = match evaluate_issuance_eligibility(&acme, key, &runtime) {
        EligibilityDecision::Eligible(attachments) => attachments,
        EligibilityDecision::AuthoritativelyIneligible => return CheckOutcome::Idle,
        EligibilityDecision::Transient => return CheckOutcome::Recheck(ELIGIBILITY_RECHECK_DELAY, trigger),
    };

    let Some(resource_generation) = acme.metadata.generation else {
        return CheckOutcome::Recheck(ELIGIBILITY_RECHECK_DELAY, trigger);
    };
    let leader_fence = match leader.as_ref() {
        Some(leader) => match leader.current_fence() {
            Some(fence) => Some(fence),
            None => return CheckOutcome::Recheck(CONTROL_PLANE_RECHECK_DELAY, trigger),
        },
        None => None,
    };
    let attempt = AcmeAttempt {
        attempt_id: Uuid::new_v4().to_string(),
        client,
        acme,
        runtime,
        leader,
        leader_fence,
        serving_attachments,
        certificate_issued: Arc::new(AtomicBool::new(false)),
        generation,
        cancel,
    };
    let status = attempt.acme.status.as_ref();
    let phase = status.map(|s| &s.phase).unwrap_or(&AcmeCertPhase::Pending);
    let persisted = status.and_then(|s| s.scheduler.as_ref());
    let same_generation = persisted.is_some_and(|s| s.observed_generation == resource_generation);
    let mut attempts_used = persisted_attempts(trigger, resource_generation, persisted);
    if matches!(phase, AcmeCertPhase::Ready) && persisted.is_some() {
        if let Err(error) = patch_scheduler_status(&api, &attempt, None).await {
            tracing::warn!(component = "acme_service", key = %key, error = %error,
                "Failed to clear a completed ACME scheduler checkpoint");
            return CheckOutcome::Recheck(CONTROL_PLANE_RECHECK_DELAY, trigger);
        }
        attempts_used = 0;
    }
    let expiry = status
        .and_then(|status| status.certificate_not_after.as_deref())
        .and_then(|value| value.parse::<DateTime<Utc>>().ok());
    if let (AcmeCertPhase::Ready, Some(status), Some(expiry)) = (phase, status, expiry) {
        let renew_at = renewal_time(
            &attempt.acme,
            status.certificate_not_before.as_deref(),
            status.last_renewal_time.as_deref(),
            expiry,
        );
        let now = Utc::now();
        if renew_at > now {
            return CheckOutcome::Wait(renewal_delay(&attempt.acme, renew_at, now), TriggerKind::Renewal);
        }
    }
    let failure = status.and_then(|s| s.last_failure_reason.as_deref());
    if !trigger.resets_retry_budget() && same_generation && !matches!(phase, AcmeCertPhase::Ready) {
        if failure == Some(CERTIFICATE_SECRET_CONFLICT) {
            return CheckOutcome::Idle;
        }
        if let Some(delay) = persisted
            .and_then(|s| s.next_retry_at.as_deref())
            .and_then(|value| parse_rfc3339_deadline(value, SystemTime::now()))
            .filter(|delay| !delay.is_zero())
        {
            return CheckOutcome::Wait(delay, TriggerKind::Retry);
        }
    }

    // Failed is shared by first issuance and renewal. Only a published certificate
    // for this destination can outlive the initial attempt budget.
    let renewal_expiry =
        expiry.filter(|_| status.and_then(|s| s.secret_name.as_ref()) == Some(&attempt.acme.spec.storage.secret_name));
    if renewal_expiry.is_none() && attempts_used >= MAX_INITIAL_ATTEMPTS {
        if !matches!(phase, AcmeCertPhase::Failed) {
            if let Err(error) = update_acme_status(&api, &attempt, &name, AcmeCertPhase::Failed, |status| {
                status.last_failure_reason = Some("ACME attempt budget exhausted after an interrupted attempt; edit the resource or use the Admin trigger to retry".to_string());
                status.last_failure_time = Some(now_rfc3339());
            }).await {
                tracing::warn!(component = "acme_service", key = %key, error = %error,
                    "Failed to persist exhausted ACME attempt state; retrying without contacting the CA");
                return CheckOutcome::Recheck(CONTROL_PLANE_RECHECK_DELAY, trigger);
            }
        }
        tracing::warn!(
            component = "acme_service",
            key = %key,
            attempts = attempts_used,
            "ACME retry limit reached; edit the resource or use the Admin trigger to reset"
        );
        return CheckOutcome::Idle;
    }
    let attempts_used = attempts_used.saturating_add(1);
    let checkpoint = AcmeSchedulerStatus {
        observed_generation: resource_generation,
        attempt_id: Some(attempt.attempt_id.clone()),
        attempts_used,
        attempt_started_at: Some(now_rfc3339()),
        next_retry_at: None,
    };
    if let Err(error) = patch_scheduler_status(&api, &attempt, Some(&checkpoint)).await {
        tracing::warn!(component = "acme_service", key = %key, error = %error,
            "Failed to reserve ACME attempt; no CA request was started");
        return CheckOutcome::Recheck(CONTROL_PLANE_RECHECK_DELAY, trigger);
    }
    CheckOutcome::Start(Box::new(AttemptPlan {
        attempt,
        renewal_expiry,
        attempts_used,
    }))
}

fn persisted_attempts(trigger: TriggerKind, resource_generation: i64, persisted: Option<&AcmeSchedulerStatus>) -> u32 {
    if trigger.resets_retry_budget() || persisted.is_none_or(|status| status.observed_generation != resource_generation)
    {
        0
    } else {
        persisted.map_or(0, |status| status.attempts_used)
    }
}

/// Use a stable start across checks. Recomputing the lifetime from "now" would
/// move the renewal deadline forward on every check.
fn renewal_time(
    acme: &EdgionAcme,
    not_before: Option<&str>,
    published: Option<&str>,
    expiry: DateTime<Utc>,
) -> DateTime<Utc> {
    let valid_start = |value: &str| value.parse::<DateTime<Utc>>().ok().filter(|start| *start < expiry);
    let published = published.and_then(valid_start);
    let Some(start) = not_before.and_then(valid_start).or(published) else {
        // No usable lifetime evidence. Recover by renewing once.
        return DateTime::<Utc>::MIN_UTC;
    };
    let lifetime = expiry - start;
    let floor = acme
        .spec
        .renewal
        .renew_before
        .as_deref()
        .map(|value| spec_duration_or(value, "renewBefore", Duration::ZERO))
        .and_then(|value| chrono::Duration::from_std(value).ok())
        .filter(|lead| *lead < lifetime && published.is_none_or(|time| *lead < expiry - time))
        .unwrap_or_default();
    // A backdated certificate may already be inside its normal window at publication.
    // Use a fixed fraction of the usable lifetime in that case to avoid an immediate loop.
    let default_lead = match published {
        Some(time) if expiry - time <= lifetime / 3 => (expiry - time) / 3,
        _ => lifetime / 3,
    };
    // A minimum just below the usable span could otherwise cause a new order
    // every few seconds. Anchor the guard to publication, never to a recheck.
    let usable = (expiry - published.unwrap_or(start)).min(lifetime);
    let minimum_use = chrono::Duration::days(1).min(usable / 3);
    expiry - default_lead.max(floor).min(usable - minimum_use)
}

fn renewal_delay(acme: &EdgionAcme, renew_at: DateTime<Utc>, now: DateTime<Utc>) -> Duration {
    let interval = spec_duration_or(
        &acme.spec.renewal.check_interval,
        "checkInterval",
        Duration::from_secs(86400),
    );
    let interval = if interval.is_zero() {
        MIN_RENEWAL_DELAY
    } else {
        interval
    };
    // Only valid certificates reach the success path. If checkpoint cleanup
    // crossed the renewal time, recheck immediately even for a short-lived leaf.
    interval.min((renew_at - now).to_std().unwrap_or_default())
}

async fn run_attempt(plan: &AttemptPlan) -> AttemptOutcome {
    let attempt = &plan.attempt;
    let (namespace, name) = attempt.resource_names();
    let api: Api<EdgionAcme> = Api::namespaced(attempt.client(), &namespace);
    let issued = issue_acme_resource(&api, attempt, plan.renewal_expiry.is_some()).await;
    let result = match issued {
        Ok((certificate, account_uri)) => finish_issued_attempt(&api, attempt, &name, certificate, &account_uri).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(outcome) => outcome,
        Err(error) => {
            if attempt.await_current_resource(&api).await.is_err() {
                return AttemptOutcome::Retired;
            }
            let next_delay = plan.retry_delay();
            let next_retry_at = next_delay.map(|delay| format_rfc3339(SystemTime::now() + delay));
            let checkpoint = AcmeSchedulerStatus {
                observed_generation: attempt.acme.metadata.generation.unwrap_or_default(),
                attempt_id: Some(attempt.attempt_id.clone()),
                attempts_used: plan.attempts_used,
                attempt_started_at: Some(now_rfc3339()),
                next_retry_at,
            };
            loop {
                if attempt.await_current_resource(&api).await.is_err() {
                    return AttemptOutcome::Retired;
                }
                let status_result = update_acme_status(&api, attempt, &name, AcmeCertPhase::Failed, |status| {
                    status.last_failure_reason = Some(format!("{error:#}"));
                    status.last_failure_time = Some(now_rfc3339());
                })
                .await;
                let checkpoint_result = patch_scheduler_status(&api, attempt, Some(&checkpoint)).await;
                if status_result.is_ok() && checkpoint_result.is_ok() {
                    break;
                }
                tracing::warn!(component = "acme_service", key = %attempt.key(),
                    "Failed to persist ACME failure checkpoint; retrying without another CA attempt");
                if attempt.wait_or_cancel(CONTROL_PLANE_RECHECK_DELAY).await.is_err() {
                    return AttemptOutcome::Retired;
                }
            }
            AttemptOutcome::Failed(next_delay)
        }
    }
}

async fn finish_issued_attempt(
    api: &Api<EdgionAcme>,
    attempt: &AcmeAttempt,
    name: &str,
    certificate: AcmeCertificateResult,
    account_uri: &str,
) -> Result<AttemptOutcome> {
    let renew_at = loop {
        match publish_certificate(attempt.client_ref(), api, attempt, &certificate, account_uri).await {
            Ok(deadline) => break deadline,
            Err(error) if error.is::<UnusableCertificate>() => return Err(error),
            Err(error) if error.is::<CertificateSecretConflict>() => {
                drop(certificate);
                return Ok(report_certificate_conflict(api, attempt, name).await);
            }
            Err(error) => {
                if attempt.await_current_resource(api).await.is_err() {
                    return Ok(AttemptOutcome::Retired);
                }
                tracing::warn!(component = "acme_service", key = %attempt.key(), error = %error,
                    "Certificate was issued but publication failed; retrying publication without contacting the CA");
                if attempt.wait_or_cancel(CONTROL_PLANE_RECHECK_DELAY).await.is_err() {
                    return Ok(AttemptOutcome::Retired);
                }
            }
        }
    };
    drop(certificate);
    loop {
        if attempt.await_current_resource(api).await.is_err() {
            return Ok(AttemptOutcome::Retired);
        }
        match patch_scheduler_status(api, attempt, None).await {
            Ok(()) => break,
            Err(error) => {
                tracing::warn!(component = "acme_service", key = %attempt.key(), error = %error,
                    "Certificate is published but the scheduler checkpoint could not be cleared; retrying");
                if attempt.wait_or_cancel(CONTROL_PLANE_RECHECK_DELAY).await.is_err() {
                    return Ok(AttemptOutcome::Retired);
                }
            }
        }
    }
    let renewal_delay = renewal_delay(&attempt.acme, renew_at, Utc::now());
    tracing::info!(component = "acme_service", key = %attempt.key(), "ACME flow completed successfully");
    Ok(AttemptOutcome::Success(renewal_delay))
}

#[derive(Debug, PartialEq, Eq)]
enum EligibilityDecision {
    Eligible(Vec<RouteListenerAttachment>),
    AuthoritativelyIneligible,
    Transient,
}

fn evaluate_issuance_eligibility(raw: &EdgionAcme, key: &str, runtime: &ControllerRuntime) -> EligibilityDecision {
    // Source ownership changes requeue raw ACME resources, including ones never
    // published here. A non-owner must not spin an eligibility retry timer.
    if !acme_is_owned(raw, runtime) {
        return EligibilityDecision::AuthoritativelyIneligible;
    }
    if validate_secret_references(raw).is_err() {
        return EligibilityDecision::AuthoritativelyIneligible;
    }
    let Some(uid) = raw.metadata.uid.as_deref() else {
        return EligibilityDecision::Transient;
    };
    let Some(generation) = raw.metadata.generation else {
        return EligibilityDecision::Transient;
    };
    let Some(processor) = runtime.processor_registry.get("EdgionAcme") else {
        return EligibilityDecision::Transient;
    };
    let Some(processed) = processor
        .get_cached_any(key)
        .and_then(|value| value.downcast::<EdgionAcme>().ok())
    else {
        return EligibilityDecision::Transient;
    };
    if processed.metadata.uid.as_deref() != Some(uid) || processed.metadata.generation != Some(generation) {
        return EligibilityDecision::Transient;
    }

    let Some(status) = processed.spec.current_status.as_ref() else {
        return EligibilityDecision::Transient;
    };
    let accepted = status.conditions.iter().find(|condition| condition.type_ == "Accepted");
    let Some(accepted) = accepted else {
        return EligibilityDecision::Transient;
    };
    if accepted.observed_generation != Some(generation) {
        return EligibilityDecision::Transient;
    }
    if accepted.status != "True" {
        return EligibilityDecision::AuthoritativelyIneligible;
    }

    let resolved_refs = status
        .conditions
        .iter()
        .find(|condition| condition.type_ == "ResolvedRefs");
    let Some(resolved_refs) = resolved_refs else {
        return EligibilityDecision::Transient;
    };
    if resolved_refs.observed_generation != Some(generation) {
        return EligibilityDecision::Transient;
    }
    let refs_eligible = resolved_refs.status == "True"
        || (resolved_refs.status == "Unknown" && resolved_refs.reason == "NeedsRegistration");
    if !refs_eligible {
        return EligibilityDecision::AuthoritativelyIneligible;
    }

    let Some(processed_attachments) = processed.spec.resolved_listener_attachments.as_deref() else {
        return EligibilityDecision::AuthoritativelyIneligible;
    };
    if processed_attachments.is_empty() || processed_attachments.len() > MAX_ACME_RESOLVED_ATTACHMENTS {
        return EligibilityDecision::AuthoritativelyIneligible;
    }

    let live_attachments = match resolve_acme_listener_attachments(raw, runtime) {
        Ok(attachments) => attachments,
        // The Gateway may not have reached the published cache yet.
        Err(AcmeGatewayRefError::ParentNotFound { .. }) => return EligibilityDecision::Transient,
        // Invalid operator input or a currently denied/unsupported live target
        // is authoritative. Its dependency requeue will notify again if the
        // condition later becomes eligible.
        Err(
            AcmeGatewayRefError::InvalidKind { .. }
            | AcmeGatewayRefError::RefNotPermitted { .. }
            | AcmeGatewayRefError::NoMatchingListener
            | AcmeGatewayRefError::NoHttpListener
            | AcmeGatewayRefError::TooManyListeners,
        ) => return EligibilityDecision::AuthoritativelyIneligible,
    };
    if live_attachments.as_slice() != processed_attachments {
        return EligibilityDecision::Transient;
    }

    EligibilityDecision::Eligible(live_attachments)
}

// ============================================================================
// ACME Flow - The core certificate issuance/renewal logic
// ============================================================================

/// Authority captured for one admitted issuance attempt.
struct AcmeAttempt {
    attempt_id: String,
    client: Client,
    acme: EdgionAcme,
    runtime: Arc<ControllerRuntime>,
    leader: Option<LeaderHandle>,
    leader_fence: Option<LeaderFence>,
    serving_attachments: Vec<RouteListenerAttachment>,
    certificate_issued: Arc<AtomicBool>,
    generation: u64,
    cancel: CancellationToken,
}

#[derive(Debug, thiserror::Error)]
enum AttemptAuthorityError {
    #[error("ACME attempt authority was lost: {0:#}")]
    Lost(anyhow::Error),
    #[error("ACME attempt authority is temporarily uncertain: {0:#}")]
    Uncertain(anyhow::Error),
}

impl AcmeAttempt {
    fn key(&self) -> String {
        let (namespace, name) = self.resource_names();
        format!("{namespace}/{name}")
    }

    fn resource_names(&self) -> (String, String) {
        (
            self.acme.metadata.namespace.as_deref().unwrap_or("default").to_string(),
            self.acme.metadata.name.as_deref().unwrap_or_default().to_string(),
        )
    }

    fn client(&self) -> Client {
        self.client.clone()
    }

    fn client_ref(&self) -> &Client {
        &self.client
    }

    async fn validate_leader_typed(&self) -> std::result::Result<(), AttemptAuthorityError> {
        if self.cancel.is_cancelled() {
            return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                "ACME attempt was cancelled"
            )));
        }
        if self.generation == 0 || current_generation() != self.generation {
            return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                "ACME service generation is no longer current"
            )));
        }
        match (&self.leader, &self.leader_fence) {
            (Some(leader), Some(fence)) => match leader.validate_fence_typed(fence).await {
                LeaderFenceValidation::Current => {}
                LeaderFenceValidation::Lost => {
                    return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                        "ACME leadership fence is no longer current"
                    )))
                }
                LeaderFenceValidation::Uncertain(error) => {
                    return Err(AttemptAuthorityError::Uncertain(
                        anyhow::Error::new(error).context("Cannot confirm ACME leadership fence"),
                    ))
                }
            },
            (None, None) if cfg!(test) => {}
            _ => {
                return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                    "ACME attempt has no leadership fence"
                )))
            }
        }
        if self.cancel.is_cancelled() || current_generation() != self.generation {
            return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                "ACME service generation changed during authority validation"
            )));
        }
        Ok(())
    }

    async fn current_resource_typed(
        &self,
        api: &Api<EdgionAcme>,
    ) -> std::result::Result<EdgionAcme, AttemptAuthorityError> {
        self.validate_leader_typed().await?;
        let name = self
            .acme
            .metadata
            .name
            .as_deref()
            .ok_or_else(|| AttemptAuthorityError::Lost(anyhow::anyhow!("EdgionAcme has no name")))?;
        let current = match api.get(name).await {
            Ok(current) => current,
            Err(kube::Error::Api(response)) if response.code == 404 => {
                return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                    "EdgionAcme no longer exists"
                )))
            }
            Err(error) => {
                return Err(AttemptAuthorityError::Uncertain(
                    anyhow::Error::new(error).context("Cannot confirm ACME publication authority"),
                ))
            }
        };
        let key = format!(
            "{}/{}",
            self.acme.metadata.namespace.as_deref().unwrap_or("default"),
            name
        );
        if self.cancel.is_cancelled()
            || current_generation() != self.generation
            || current.metadata.deletion_timestamp.is_some()
            || current.metadata.uid != self.acme.metadata.uid
            || current.metadata.generation != self.acme.metadata.generation
        {
            return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                "ACME resource identity or generation changed"
            )));
        }
        match evaluate_issuance_eligibility(&current, &key, &self.runtime) {
            EligibilityDecision::Eligible(attachments) => {
                if attachments != self.serving_attachments {
                    return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                        "ACME serving listeners changed"
                    )));
                }
            }
            EligibilityDecision::AuthoritativelyIneligible => {
                return Err(AttemptAuthorityError::Lost(anyhow::anyhow!(
                    "ACME serving authority was revoked"
                )))
            }
            EligibilityDecision::Transient => {
                return Err(AttemptAuthorityError::Uncertain(anyhow::anyhow!(
                    "ACME serving authority is not yet converged"
                )))
            }
        }
        self.validate_leader_typed().await?;
        Ok(current)
    }

    async fn current_resource(&self, api: &Api<EdgionAcme>) -> Result<EdgionAcme> {
        self.current_resource_typed(api).await.map_err(anyhow::Error::new)
    }

    async fn await_current_resource(&self, api: &Api<EdgionAcme>) -> Result<EdgionAcme> {
        loop {
            match self.current_resource_typed(api).await {
                Ok(current) => return Ok(current),
                Err(AttemptAuthorityError::Lost(error)) => return Err(error),
                Err(AttemptAuthorityError::Uncertain(error)) => {
                    tracing::warn!(component = "acme_service", key = %self.key(), error = %error,
                        "ACME attempt authority is temporarily uncertain; retrying in place");
                    self.wait_or_cancel(CONTROL_PLANE_RECHECK_DELAY).await?;
                }
            }
        }
    }

    async fn wait_or_cancel(&self, delay: Duration) -> Result<()> {
        tokio::select! {
            _ = tokio::time::sleep(delay) => Ok(()),
            _ = self.cancel.cancelled() => anyhow::bail!("ACME attempt was cancelled"),
        }
    }
}

#[async_trait::async_trait]
impl AcmeOperationGuard for AcmeAttempt {
    async fn check(&self, _operation: &'static str) -> Result<()> {
        let (namespace, _) = self.resource_names();
        let api: Api<EdgionAcme> = Api::namespaced(self.client.clone(), &namespace);
        self.await_current_resource(&api).await.map(|_| ())
    }

    async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }
}

/// Run the CA-facing part of an attempt and retain the certificate in memory so
/// publication retries never repeat issuance within this service generation.
async fn issue_acme_resource(
    api: &Api<EdgionAcme>,
    attempt: &AcmeAttempt,
    is_renewal: bool,
) -> Result<(AcmeCertificateResult, String)> {
    let acme = &attempt.acme;
    let name = acme.metadata.name.as_deref().context("EdgionAcme has no name")?;

    // 1. Update status to Issuing/Renewing
    let phase = if is_renewal {
        AcmeCertPhase::Renewing
    } else {
        AcmeCertPhase::Issuing
    };
    update_acme_status(api, attempt, name, phase, |_| {}).await?;

    // 2. Create or restore ACME account
    let acme_client = get_or_create_acme_account(attempt).await?;

    // 3. Execute HTTP-01 and obtain the certificate
    let cert_result = execute_http01_flow(attempt, api, name, &acme_client, acme).await?;

    let account_uri = acme_client.account_id().to_string();
    Ok((cert_result, account_uri))
}

const CERTIFICATE_SECRET_CONFLICT: &str =
    "CertificateSecretConflict: choose a new storage.secretName or resolve the ownership conflict and retry";

#[derive(Debug, thiserror::Error)]
#[error("{CERTIFICATE_SECRET_CONFLICT}")]
struct CertificateSecretConflict;

#[derive(Debug, thiserror::Error)]
#[error("Issued ACME certificate has missing or expired validity; check the issuer and controller clock")]
struct UnusableCertificate;

// The attempt is already checkpointed. Retry only the status write until it
// succeeds or this attempt retires. A spec change or Admin trigger can retry.
async fn report_certificate_conflict(api: &Api<EdgionAcme>, attempt: &AcmeAttempt, name: &str) -> AttemptOutcome {
    let mut warned = false;
    loop {
        if attempt.await_current_resource(api).await.is_err() {
            return AttemptOutcome::Retired;
        }
        let result = update_acme_status(api, attempt, name, AcmeCertPhase::Failed, |status| {
            status.last_failure_reason = Some(CertificateSecretConflict.to_string());
            status.last_failure_time = Some(now_rfc3339());
        })
        .await;
        let Err(error) = result else {
            return AttemptOutcome::Failed(None);
        };
        if !warned {
            let api_code = match error.downcast_ref::<kube::Error>() {
                Some(kube::Error::Api(response)) => Some(response.code),
                _ => None,
            };
            tracing::warn!(
                component = "acme_service",
                kind = "EdgionAcme",
                key_name = %attempt.key(),
                rv = attempt.acme.metadata.resource_version.as_deref(),
                api_code,
                "Failed to persist certificate ownership conflict; retrying status only"
            );
            warned = true;
        }
        if attempt.wait_or_cancel(CONTROL_PLANE_RECHECK_DELAY).await.is_err() {
            return AttemptOutcome::Retired;
        }
    }
}

/// Kept separate from CA IO so publication after a resource change is testable.
async fn publish_certificate(
    client: &Client,
    api: &Api<EdgionAcme>,
    attempt: &AcmeAttempt,
    cert_result: &AcmeCertificateResult,
    account_uri: &str,
) -> Result<DateTime<Utc>> {
    let acme = &attempt.acme;
    let namespace = acme.metadata.namespace.as_deref().unwrap_or("default");
    let name = acme.metadata.name.as_deref().context("EdgionAcme has no name")?;
    let key = format!("{}/{}", namespace, name);

    // Preflight every active destination before either output can be written.
    let refs = AcmeRefs::from_acme(acme);
    let outputs = refs.outputs()?;
    let certificate_target = outputs.certificate()?;
    let tls_target = outputs.tls()?;
    // An expired leaf cannot be repaired by retrying publication of the same bytes.
    let cert_info = parse_cert_info(&cert_result.certificate_pem);
    let expiry = cert_info
        .not_after
        .as_deref()
        .and_then(|value| value.parse::<DateTime<Utc>>().ok())
        .filter(|expiry| *expiry > Utc::now())
        .ok_or(UnusableCertificate)?;

    // 4. Store certificate in K8s Secret
    attempt.current_resource(api).await?;
    create_or_update_cert_secret(client, attempt, cert_result, expiry).await?;

    // 5. Create/update EdgionTls if enabled
    if acme.spec.auto_edgion_tls.enabled {
        attempt.current_resource(api).await?;
        create_or_update_edgion_tls(client, attempt).await?;
    }

    // 6. Update status to Ready
    let published = now_rfc3339();
    let renew_at = renewal_time(acme, cert_info.not_before.as_deref(), Some(&published), expiry);
    update_acme_status(api, attempt, name, AcmeCertPhase::Ready, |status| {
        status.certificate_serial = cert_info.serial.clone();
        status.certificate_not_before = cert_info.not_before;
        status.certificate_not_after = cert_info.not_after.clone();
        status.last_renewal_time = Some(published);
        status.last_failure_reason = None;
        status.last_failure_time = None;
        status.secret_name = Some(certificate_target.name().to_string());
        if acme.spec.auto_edgion_tls.enabled {
            status.edgion_tls_name = tls_target.map(|target| target.name().to_string());
        }
        status.account_uri = Some(account_uri.to_string());
    })
    .await?;

    tracing::info!(
        component = "acme_service",
        key = %key,
        secret = %acme.spec.storage.secret_name,
        not_after = ?cert_info.not_after,
        "Certificate issued and stored successfully"
    );

    Ok(renew_at)
}

// ============================================================================
// HTTP-01 Challenge Flow
// ============================================================================

async fn execute_http01_flow(
    attempt: &AcmeAttempt,
    api: &Api<EdgionAcme>,
    name: &str,
    acme_client: &AcmeClient,
    acme: &EdgionAcme,
) -> Result<AcmeCertificateResult> {
    let spec = &acme.spec;
    tracing::info!(
        component = "acme_service",
        name = %name,
        domains = ?spec.domains,
        "Starting HTTP-01 challenge flow"
    );
    let (pending, mut order_ctx) = acme_client
        .prepare_http01_order(&spec.domains, attempt)
        .await
        .context("Failed to prepare HTTP-01 ACME order")?;

    let expire_at = (SystemTime::now().duration_since(UNIX_EPOCH)? + super::CHALLENGE_TTL).as_secs();
    let challenges: Vec<_> = pending
        .into_iter()
        .map(|p| ActiveHttpChallenge {
            domain: p.domain,
            token: p.token,
            key_authorization: p.key_authorization,
            expire_at,
        })
        .collect();
    let guard = ChallengeGuard { attempt, expire_at };
    let issue = async {
        if !challenges.is_empty() {
            acme_client
                .activate_http01_challenges(&mut order_ctx, &guard)
                .await
                .context("Failed to activate HTTP-01 challenges")?;
            tracing::info!(
                component = "acme_service",
                name = %name,
                "ACME server notified, waiting for challenge validation"
            );
        }
        acme_client
            .complete_http01_order(order_ctx, &spec.domains, &spec.key_type, attempt)
            .await
    };
    with_http01_challenges(attempt, api, name, &challenges, &guard, issue).await
}

/// Only poll the CA operation after readiness. Keep responses available if
/// activation fails while the CA may already be validating a challenge.
async fn with_http01_challenges(
    attempt: &AcmeAttempt,
    api: &Api<EdgionAcme>,
    name: &str,
    challenges: &[ActiveHttpChallenge],
    guard: &ChallengeGuard<'_>,
    issue: impl Future<Output = Result<AcmeCertificateResult>>,
) -> Result<AcmeCertificateResult> {
    let ready = if challenges.is_empty() {
        tracing::info!(
            component = "acme_service",
            name = %name,
            "All authorizations already valid, skipping challenge"
        );
        Ok(())
    } else {
        tracing::info!(
            component = "acme_service",
            name = %name,
            challenge_count = challenges.len(),
            "Pushing HTTP-01 challenge tokens to CRD"
        );
        patch_active_challenges(api, attempt, name, Some(challenges)).await?;
        wait_for_readiness(guard, &attempt.acme.spec, challenges).await
    };
    let cert_result = match ready {
        Ok(()) => issue.await,
        Err(error) => Err(error),
    };

    // Keep an issued certificate through resource notifications. Each write
    // still revalidates ownership, conditions and the admitted listeners.
    if cert_result.is_ok() {
        attempt.certificate_issued.store(true, Ordering::Release);
    }
    let cert_result = cert_result.context("Failed to complete HTTP-01 ACME order");

    // An incomplete activation can still have a CA request in flight. The
    // published tokens retain their original expiry and serving authority.
    if cert_result
        .as_ref()
        .is_err_and(|error| error.is::<Http01ActivationInFlight>())
    {
        return cert_result;
    }
    if let Err(e) = patch_active_challenges(api, attempt, name, None).await {
        tracing::warn!(
            component = "acme_service",
            name = %name,
            error = %e,
            "Failed to clear challenge tokens (non-fatal)"
        );
    }

    cert_result
}

/// Fetch the EAB HMAC key from `external_account_binding.key_secret_ref`.
/// Returns `Ok(None)` when no EAB is configured, `Ok(Some(key))` when present,
/// and `Err` when configured but the Secret / `hmacKey` entry is missing or
/// malformed (which blocks registration — EAB is a CA-side precondition).
async fn fetch_eab_hmac(client: &Client, acme: &EdgionAcme) -> Result<Option<String>> {
    validate_secret_references(acme).map_err(anyhow::Error::msg)?;
    let refs = AcmeRefs::from_acme(acme);
    let Some(field) = refs.eab() else {
        return Ok(None);
    };
    let token = field.token();
    let target = token.validated()?.target();
    let ns = target.scope().namespace().context("EAB Secret namespace is missing")?;
    let api: Api<Secret> = Api::namespaced(client.clone(), ns);
    let secret = api.get(target.name()).await.context("Failed to fetch EAB key Secret")?;
    field
        .validate_api_secret(&secret)
        .context("EAB Secret does not match its declared reference")?;
    let data = secret.data.as_ref().context("EAB key Secret has no data")?;
    let bytes = data.get("hmacKey").context("EAB key Secret missing 'hmacKey' entry")?;
    let hmac = String::from_utf8(bytes.0.clone()).context("EAB hmacKey is not valid UTF-8")?;
    Ok(Some(hmac))
}

// ============================================================================
// ACME Account Management
// ============================================================================

/// Get or create an ACME account for the given resource.
///
/// Uses `spec.privateKeySecretRef` and the `accountCredentials` data key (see `ACME_ACCOUNT_KEY`).
/// - Secret not found: register, then create Secret (with ownerReferences only for a same-namespace owner with a UID).
/// - Secret exists with valid `accountCredentials`:
///   restore — **no overwrite** (backup / operator restore).
/// - Secret exists but missing that key: register, then **merge-patch** `accountCredentials` only
///   (self-managed empty Secret).
/// - Key present but JSON invalid: **error** (operator must fix; we do not re-register over it).
async fn get_or_create_acme_account(attempt: &AcmeAttempt) -> Result<AcmeClient> {
    let acme = &attempt.acme;
    validate_secret_references(acme).map_err(anyhow::Error::msg)?;
    let client = attempt.client_ref();
    let refs = AcmeRefs::from_acme(acme);
    let field = refs.account();
    let token = field.token();
    let target = token.validated()?.target();
    let acme_name = acme.metadata.name.as_deref().context("EdgionAcme has no name")?;
    let secret_name = target.name();
    let secret_ns = target
        .scope()
        .namespace()
        .context("ACME account Secret namespace is missing")?;
    let secret_api: Api<Secret> = Api::namespaced(client.clone(), secret_ns);

    let eab_kid = acme.spec.external_account_binding.as_ref().map(|e| e.key_id.as_str());

    match secret_api.get(secret_name).await {
        Ok(secret) => {
            field
                .validate_api_secret(&secret)
                .context("ACME account Secret does not match its declared reference")?;
            let data = secret.data.as_ref();
            if let Some(map) = data {
                if let Some(zjson) = extract_account_json_string(map)? {
                    let creds = account_credentials_from_json(&zjson)?;
                    tracing::info!(
                        component = "acme_service",
                        name = %acme_name,
                        "Restored ACME account from Secret"
                    );
                    attempt.check("restore ACME account").await?;
                    return AcmeClient::from_credentials(creds).await;
                }
            }
            // Secret object exists, but no account key yet — pre-created empty (self-managed)
            let eab_hmac = fetch_eab_hmac(client, acme).await?;
            let (acme_client, credentials) = AcmeClient::new(
                &acme.spec.server,
                &acme.spec.email,
                eab_kid,
                eab_hmac.as_deref(),
                attempt,
            )
            .await
            .context("Failed to create ACME account")?;

            let creds_json =
                Zeroizing::new(serde_json::to_string(&credentials).context("Failed to serialize account credentials")?);
            if let Some(existing) = persist_registered_account(attempt, secret, &creds_json).await? {
                attempt.check("restore concurrently persisted ACME account").await?;
                return AcmeClient::from_credentials(existing).await;
            }

            tracing::info!(
                component = "acme_service",
                name = %acme_name,
                account_id = %acme_client.account_id(),
                "New ACME account registered; credentials merge-patched into existing Secret"
            );
            Ok(acme_client)
        }
        Err(kube::Error::Api(resp)) if resp.code == 404 => {
            tracing::info!(
                component = "acme_service",
                name = %acme_name,
                "No account Secret yet; creating ACME account and Secret"
            );
            let eab_hmac = fetch_eab_hmac(client, acme).await?;
            let (acme_client, credentials) = AcmeClient::new(
                &acme.spec.server,
                &acme.spec.email,
                eab_kid,
                eab_hmac.as_deref(),
                attempt,
            )
            .await
            .context("Failed to create ACME account")?;

            let creds_json =
                Zeroizing::new(serde_json::to_string(&credentials).context("Failed to serialize account credentials")?);
            attempt.check("persist ACME account credentials").await?;
            create_account_secret(client, &field, &creds_json).await?;

            tracing::info!(
                component = "acme_service",
                name = %acme_name,
                account_id = %acme_client.account_id(),
                "New ACME account created and Secret persisted"
            );
            Ok(acme_client)
        }
        Err(e) => Err(e).context("Failed to get ACME account Secret"),
    }
}

/// Retain newly registered credentials across control-plane uncertainty. An
/// existing valid account always wins a CAS conflict; never overwrite it.
async fn persist_registered_account(
    attempt: &AcmeAttempt,
    mut snapshot: Secret,
    credentials: &Zeroizing<String>,
) -> Result<Option<instant_acme::AccountCredentials>> {
    let refs = AcmeRefs::from_acme(&attempt.acme);
    let field = refs.account();
    let token = field.token();
    let target = token.validated()?.target();
    let namespace = target
        .scope()
        .namespace()
        .context("ACME account Secret namespace is missing")?;
    let name = target.name();
    let api: Api<Secret> = Api::namespaced(attempt.client_ref().clone(), namespace);
    field
        .validate_api_secret(&snapshot)
        .context("ACME account Secret does not match its declared reference")?;
    let original_uid = snapshot.metadata.uid.clone();
    loop {
        attempt.check("persist ACME account credentials").await?;
        field
            .validate_api_secret(&snapshot)
            .context("ACME account Secret does not match its declared reference")?;
        if snapshot.metadata.uid != original_uid || snapshot.metadata.deletion_timestamp.is_some() {
            anyhow::bail!("ACME account Secret was replaced or is being deleted; retry with its current identity");
        }
        if let Some(json) = snapshot
            .data
            .as_ref()
            .map(extract_account_json_string)
            .transpose()?
            .flatten()
        {
            return account_credentials_from_json(&json).map(Some);
        }
        match patch_account_key_into_existing_secret(attempt.client_ref(), &field, &snapshot, credentials).await {
            Ok(()) => return Ok(None),
            Err(error) => match error.downcast_ref::<kube::Error>() {
                Some(kube::Error::Api(response)) if response.code == 409 || response.code >= 500 => {}
                Some(kube::Error::Api(_)) | None => return Err(error),
                Some(_) => {}
            },
        }
        // A conflict or ambiguous response requires a fresh snapshot before any
        // retry. Delay also bounds contention with a concurrent Secret writer.
        loop {
            attempt.wait_or_cancel(CONTROL_PLANE_RECHECK_DELAY).await?;
            attempt.check("refresh ACME account Secret after conflict").await?;
            match api.get(name).await {
                Ok(current) => {
                    snapshot = current;
                    break;
                }
                Err(kube::Error::Api(response)) if response.code < 500 => return Err(kube::Error::Api(response).into()),
                Err(_) => continue,
            }
        }
    }
}

// ============================================================================
// K8s Resource Operations
// ============================================================================

/// Publish the in-flight HTTP-01 challenge tokens on `status.activeChallenges`
/// via Server-Side Apply against the `/status` subresource.
///
/// Uses a dedicated field manager (`edgion-acme-challenges`) so this writer
/// does not collide with `update_acme_status`, which uses
/// `edgion-acme-controller` and never touches `activeChallenges`.
///
/// Pass `None` (or an empty slice) to clear the field — sending an empty array
/// keeps ownership under our manager and zeroes the observable token list.
async fn patch_active_challenges(
    api: &Api<EdgionAcme>,
    attempt: &AcmeAttempt,
    name: &str,
    challenges: Option<&[ActiveHttpChallenge]>,
) -> Result<()> {
    let current = attempt.await_current_resource(api).await?;
    let resource_version = current
        .metadata
        .resource_version
        .context("EdgionAcme has no resourceVersion")?;
    let active = challenges.unwrap_or(&[]);
    let patch = serde_json::json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionAcme",
        "metadata": { "name": name, "uid": current.metadata.uid, "resourceVersion": resource_version },
        "status": {
            "activeChallenges": active,
        }
    });

    let pp = PatchParams::apply("edgion-acme-challenges").force();
    api.patch_status(name, &pp, &Patch::Apply(patch))
        .await
        .context("Failed to patch activeChallenges into status")?;

    Ok(())
}

/// Persist or clear the scheduler-owned recovery checkpoint. This dedicated
/// field manager never owns lifecycle, condition, or challenge fields.
async fn patch_scheduler_status(
    api: &Api<EdgionAcme>,
    attempt: &AcmeAttempt,
    scheduler: Option<&AcmeSchedulerStatus>,
) -> Result<()> {
    let current = attempt.current_resource(api).await?;
    let name = current.metadata.name.as_deref().context("EdgionAcme has no name")?;
    let resource_version = current
        .metadata
        .resource_version
        .context("EdgionAcme has no resourceVersion")?;
    // Omit the field to remove this manager's previous SSA ownership/value.
    // Explicit null is rejected by the non-nullable scheduler CRD schema.
    let status = match scheduler {
        Some(scheduler) => serde_json::json!({ "scheduler": scheduler }),
        None => serde_json::json!({}),
    };
    let patch = serde_json::json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionAcme",
        "metadata": {
            "name": name,
            "uid": current.metadata.uid,
            "resourceVersion": resource_version,
        },
        "status": status,
    });
    let params = PatchParams::apply("edgion-acme-scheduler").force();
    api.patch_status(name, &params, &Patch::Apply(patch))
        .await
        .context("Failed to update ACME scheduler checkpoint")?;
    Ok(())
}

/// Update EdgionAcme status using Server-Side Apply.
///
/// SSA avoids the read-modify-write race condition by letting the K8s API
/// server atomically merge fields. Only the fields we explicitly set will
/// be managed; other controllers' fields are preserved.
async fn update_acme_status<F>(
    api: &Api<EdgionAcme>,
    attempt: &AcmeAttempt,
    name: &str,
    phase: AcmeCertPhase,
    modify: F,
) -> Result<()>
where
    F: FnOnce(&mut EdgionAcmeStatus),
{
    let current = attempt.current_resource(api).await?;
    let resource_version = current
        .metadata
        .resource_version
        .context("EdgionAcme has no resourceVersion")?;
    // Omitting fields owned by this SSA manager would erase the last published
    // certificate on Renewing/Failed. Keep the other status writers independent.
    let previous = current.status.unwrap_or_default();
    let mut status = EdgionAcmeStatus {
        phase,
        certificate_not_before: previous.certificate_not_before,
        certificate_not_after: previous.certificate_not_after,
        certificate_serial: previous.certificate_serial,
        secret_name: previous.secret_name,
        last_renewal_time: previous.last_renewal_time,
        ..Default::default()
    };
    modify(&mut status);

    let patch = serde_json::json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionAcme",
        "metadata": { "name": name, "uid": current.metadata.uid, "resourceVersion": resource_version },
        "status": status
    });

    let pp = PatchParams::apply("edgion-acme-controller").force();
    // Try status subresource first; only fall back when the subresource is absent (404/405).
    match api.patch_status(name, &pp, &Patch::Apply(patch.clone())).await {
        Ok(_) => {}
        Err(kube::Error::Api(ref e)) if e.code == 404 => {
            api.patch(name, &pp, &Patch::Apply(patch))
                .await
                .context("Failed to update EdgionAcme status")?;
        }
        Err(e) => return Err(e).context("Failed to patch EdgionAcme status"),
    }

    Ok(())
}

/// Create or update the K8s TLS Secret with the issued certificate
async fn create_or_update_cert_secret(
    client: &Client,
    attempt: &AcmeAttempt,
    cert: &AcmeCertificateResult,
    expiry: DateTime<Utc>,
) -> Result<()> {
    let refs = AcmeRefs::from_acme(&attempt.acme);
    let outputs = refs.outputs()?;
    let target = outputs.certificate()?;
    let namespace = target
        .scope()
        .namespace()
        .context("Certificate target namespace is missing")?;
    let name = target.name();
    let acme_resource_name = attempt
        .acme
        .metadata
        .name
        .as_deref()
        .context("EdgionAcme has no name")?;
    let issuer_uid = attempt
        .acme
        .metadata
        .uid
        .as_deref()
        .filter(|uid| !uid.is_empty())
        .context("EdgionAcme has no UID")?;
    let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let current = api
        .get_opt(name)
        .await
        .context("Failed to read TLS certificate Secret")?;
    attempt.check("publish TLS certificate Secret").await?;
    if let Some(current) = &current {
        outputs.validate_certificate_metadata(&current.metadata)?;
        let meta = &current.metadata;
        let label = |key: &str| meta.labels.as_ref()?.get(key).map(String::as_str);
        if current.type_.as_deref() != Some("kubernetes.io/tls")
            || label(managed_by::KEY) != Some(managed_by::ACME)
            || label(EDGION_IO_ACME_RESOURCE) != Some(acme_resource_name)
            || meta
                .annotations
                .as_ref()
                .and_then(|a| a.get(ACME_RESOURCE_UID))
                .map(String::as_str)
                != Some(issuer_uid)
            || meta.uid.as_deref().is_none_or(str::is_empty)
            || meta.resource_version.as_deref().is_none_or(str::is_empty)
        {
            return Err(CertificateSecretConflict.into());
        }
    }

    // The Secret read and authority check can outlast the certificate.
    if expiry <= Utc::now() {
        return Err(UnusableCertificate.into());
    }

    // Zeroize the intermediate key bytes when this variable goes out of scope.
    // Note: `ByteString` takes ownership of a `Vec<u8>`; after `clone()` below
    // the underlying data in `ByteString` is no longer tracked by Zeroizing,
    // but this ensures the `tls_key_bytes` temp itself is wiped on drop.
    let tls_key_bytes: Zeroizing<Vec<u8>> = Zeroizing::new(cert.private_key_pem.as_bytes().to_vec());
    let secret = Secret {
        metadata: kube::api::ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(namespace.to_string()),
            uid: current.as_ref().and_then(|secret| secret.metadata.uid.clone()),
            resource_version: current
                .as_ref()
                .and_then(|secret| secret.metadata.resource_version.clone()),
            annotations: Some(BTreeMap::from([(
                ACME_RESOURCE_UID.to_string(),
                issuer_uid.to_string(),
            )])),
            labels: Some(BTreeMap::from([
                (managed_by::KEY.to_string(), managed_by::ACME.to_string()),
                (EDGION_IO_ACME_RESOURCE.to_string(), acme_resource_name.to_string()),
            ])),
            ..Default::default()
        },
        data: Some(BTreeMap::from([
            (
                "tls.crt".to_string(),
                ByteString(cert.certificate_pem.as_bytes().to_vec()),
            ),
            ("tls.key".to_string(), ByteString(tls_key_bytes.to_vec())),
        ])),
        type_: Some("kubernetes.io/tls".to_string()),
        ..Default::default()
    };

    if current.is_some() {
        // Force only after ownership validation, with the observed UID and version.
        let pp = PatchParams::apply("edgion-acme-controller").force();
        api.patch(name, &pp, &Patch::Apply(secret))
            .await
            .context("Failed to update TLS certificate Secret")?;
    } else {
        // A concurrent creator must win. The publication retry reads and checks it again.
        api.create(&Default::default(), &secret)
            .await
            .context("Failed to create TLS certificate Secret")?;
    }

    tracing::info!(
        component = "acme_service",
        namespace = %namespace,
        secret = %name,
        "Certificate Secret created/updated"
    );

    Ok(())
}

/// Create or update the EdgionTls resource for the issued certificate
async fn create_or_update_edgion_tls(client: &Client, attempt: &AcmeAttempt) -> Result<()> {
    let acme = &attempt.acme;
    let refs = AcmeRefs::from_acme(acme);
    let outputs = refs.outputs()?;
    let tls = outputs.tls()?.context("Automatic EdgionTls is disabled")?;
    let namespace = tls
        .scope()
        .namespace()
        .context("EdgionTls target namespace is missing")?;
    let tls_name = tls.name();
    let certificate = outputs.certificate()?;
    let secret_ns = certificate
        .scope()
        .namespace()
        .context("Certificate target namespace is missing")?;

    // Build parent_refs
    let parent_refs = acme.spec.auto_edgion_tls.parent_refs.clone();

    // Build EdgionTls JSON for server-side apply
    let mut edgion_tls = serde_json::json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionTls",
        "metadata": {
            "name": tls_name,
            "namespace": namespace,
            "labels": {
                "edgion.io/managed-by": "acme",
                "edgion.io/acme-resource": acme.metadata.name.as_deref().context("EdgionAcme has no name")?,
            }
        },
        "spec": {
            "hosts": acme.spec.domains,
            "secretRef": {
                "name": acme.spec.storage.secret_name,
                "namespace": secret_ns,
            },
            "parentRefs": parent_refs,
        }
    });

    // Erase the typed resource so the dynamic API retains its declared plural.
    let ar = ApiResource::erase::<EdgionTls>(&());
    let api: Api<DynamicObject> = Api::namespaced_with(client.clone(), namespace, &ar);
    let current = api.get_opt(tls_name).await.context("Failed to read EdgionTls")?;
    attempt.check("publish EdgionTls").await?;
    if let Some(current) = &current {
        outputs.validate_tls_metadata(&current.metadata)?;
    }

    let metadata = edgion_tls
        .get_mut("metadata")
        .and_then(serde_json::Value::as_object_mut)
        .context("Generated EdgionTls metadata is not an object")?;
    if let Some(current) = current {
        if let Some(uid) = current.metadata.uid {
            metadata.insert("uid".to_string(), serde_json::Value::String(uid));
        }
        if let Some(resource_version) = current.metadata.resource_version {
            metadata.insert(
                "resourceVersion".to_string(),
                serde_json::Value::String(resource_version),
            );
        }
    }

    // `force`: EdgionTls is an operator-facing CRD, so a hand-created or hand-edited
    // instance (owned by kubectl) is expected; without force the apply 409s and ACME
    // can never wire its issued cert up. SSA force only claims the fields this apply
    // writes — operator edits to other fields survive. Mirrors the forced `patch_status`
    // calls above. (Guard: cicd/checks/check_ssa_force.py)
    let pp = PatchParams::apply("edgion-acme-controller").force();
    api.patch(tls_name, &pp, &Patch::Apply(edgion_tls))
        .await
        .context("Failed to create/update EdgionTls")?;

    tracing::info!(
        component = "acme_service",
        namespace = %namespace,
        edgion_tls = %tls_name,
        "EdgionTls resource created/updated"
    );

    Ok(())
}

// ============================================================================
// Certificate Parsing
// ============================================================================

#[derive(Default)]
struct CertInfo {
    serial: Option<String>,
    not_before: Option<String>,
    not_after: Option<String>,
}

/// Persist both endpoints of the leaf certificate's validity in RFC 3339.
fn parse_cert_info(pem: &str) -> CertInfo {
    let Ok((_, pem_obj)) = x509_parser::pem::parse_x509_pem(pem.as_bytes()) else {
        return CertInfo::default();
    };
    let Ok(cert) = pem_obj.parse_x509() else {
        return CertInfo::default();
    };
    let timestamp = |seconds| DateTime::<Utc>::from_timestamp(seconds, 0).map(|dt| format_rfc3339(dt.into()));
    CertInfo {
        serial: Some(cert.serial.to_str_radix(16)),
        not_before: timestamp(cert.validity().not_before.timestamp()),
        not_after: timestamp(cert.validity().not_after.timestamp()),
    }
}

// ============================================================================
// Utility
// ============================================================================

/// Parse a "namespace/name" resource key. Falls back to ("default", key) when '/' is absent.
fn parse_resource_key(key: &str) -> (String, String) {
    let parts: Vec<&str> = key.splitn(2, '/').collect();
    if parts.len() == 2 {
        (parts[0].to_string(), parts[1].to_string())
    } else {
        ("default".to_string(), key.to_string())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/services/acme/service_test.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/support/services/acme/service.rs"]
mod test_support;
#[cfg(test)]
pub(crate) use test_support::{NotificationCapture, ACME_TEST_MUTEX};
