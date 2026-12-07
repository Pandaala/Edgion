//! Shared infrastructure for non-Kubernetes configuration center backends
//! (FileSystem and Etcd modes).

use std::fmt::Debug;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use k8s_openapi::api::core::v1::{ConfigMap, Secret, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::Resource;
use parking_lot::{Mutex, RwLock};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::conf_mgr::conf_center::etcd::leadership_gate::LeaderHandle;
use crate::conf_mgr::conf_center::recovery::{ran_stably, FailureAction, FailureBudget};
use crate::conf_mgr::sync_runtime::resource_processor::handlers::GatewayClassOwnership;
use crate::conf_mgr::sync_runtime::resource_processor::{
    run_post_cache_ready_revalidations, BackendTlsPolicyHandler, ConfigMapHandler, EdgionAcmeHandler,
    EdgionBackendHandler, EdgionBackendTrafficPolicyHandler, EdgionConfigDataHandler, EdgionGatewayConfigHandler,
    EdgionPluginsHandler, EdgionStreamPluginsHandler, EdgionTlsHandler, EndpointSliceHandler, GatewayClassHandler,
    GatewayHandler, GrpcRouteHandler, HttpRouteHandler, LinkSysHandler, ProcessorHandler, ReferenceGrantHandler,
    ResourceProcessor, SecretHandler, ServiceHandler, TcpRouteHandler, TlsRouteHandler, UdpRouteHandler,
};
use crate::conf_mgr::sync_runtime::{ShutdownHandle, ShutdownSignal};
use crate::conf_mgr::ControllerRuntime;
use crate::conf_sync::conf_server::ConfigSyncServer;
use edgion_resources::prelude_resources::*;
use edgion_resources::ResourceMeta;

/// Cancellation and descendant ownership for one local-backend iteration.
/// Register tasks synchronously before they run, including tasks spawned by
/// other tracked tasks. The center joins the top-level spawner before draining.
#[derive(Clone, Default)]
pub struct LocalTaskScope {
    pub(super) cancel: CancellationToken,
    pub(super) tracker: TaskTracker,
}

impl LocalTaskScope {
    pub(super) fn spawn(
        &self,
        future: impl std::future::Future<Output = Result<()>> + Send + 'static,
    ) -> JoinHandle<Result<()>> {
        let cancel = self.cancel.clone();
        self.tracker.spawn(async move {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Ok(()),
                result = future => result,
            }
        })
    }
}

/// Shared state for non-Kubernetes configuration center backends.
///
/// Holds the lifecycle handles and shared runtime that are identical between
/// `FileSystemCenter` and `EtcdCenter`. Each backend embeds this as `base`.
pub struct CenterBase {
    config_sync_server: RwLock<Option<Arc<ConfigSyncServer>>>,
    shutdown_handle: Mutex<Option<ShutdownHandle>>,
    controller_handle: Mutex<Option<JoinHandle<()>>>,
    runtime: Arc<ControllerRuntime>,
    /// Single startup bound (`cache_ready_deadline_secs`); phase waits are unbounded.
    ready_deadline: Duration,
}

impl CenterBase {
    /// Create a new `CenterBase` with all handles initialised to `None`.
    pub fn new(ready_deadline: Duration) -> Self {
        let runtime = Arc::new(ControllerRuntime::new());
        runtime.set_managed_credentials_supported(false);
        // single_publisher stays true (ControllerRuntime::new default): persist=false is allowed on FS/etcd.
        Self {
            config_sync_server: RwLock::new(None),
            shutdown_handle: Mutex::new(None),
            controller_handle: Mutex::new(None),
            runtime,
            ready_deadline,
        }
    }

    // ==================== Private helper methods ====================

    fn set_config_sync_server(&self, server: Option<Arc<ConfigSyncServer>>, component: &str) {
        let mut sync_server = self.config_sync_server.write();
        let was_ready = sync_server.is_some();
        let is_ready = server.is_some();
        *sync_server = server;

        if was_ready != is_ready {
            tracing::info!(
                component = component,
                was_ready = was_ready,
                is_ready = is_ready,
                "ConfigSyncServer state changed"
            );
        }
    }

    fn set_shutdown_handle(&self, handle: ShutdownHandle) {
        *self.shutdown_handle.lock() = Some(handle);
    }

    fn set_controller_handle(&self, handle: JoinHandle<()>) {
        *self.controller_handle.lock() = Some(handle);
    }

    async fn stop_iteration(&self, scope: &LocalTaskScope, component: &str) {
        let old_css = self.config_sync_server();
        self.set_config_sync_server(None, component);
        scope.cancel.cancel();
        let handle = self.controller_handle.lock().take();
        if let Some(handle) = handle {
            handle.abort();
            let _ = handle.await;
        }
        // Closing does not prevent registration. Joining the root spawner and
        // tracking every child before it runs prevents an empty-set race.
        scope.tracker.close();
        scope.tracker.wait().await;
        if let Some(css) = old_css {
            css.clear_all();
        }
        self.runtime.reset();
    }

    async fn wait_registry_ready(&self, component: &str) -> bool {
        let registry = &self.runtime.processor_registry;
        let timeout = self.ready_deadline;
        let timeout_secs = timeout.as_secs();
        let start = std::time::Instant::now();
        let notify = registry.ready_notify.clone();

        // Phase A: wait for all processors to be registered (Phase 1 + Phase 2).
        while !registry.is_registration_complete() {
            let elapsed = Instant::now().saturating_duration_since(start);
            if elapsed >= timeout {
                tracing::warn!(
                    component = component,
                    timeout_secs = timeout_secs,
                    "Timeout waiting for processor registration to complete"
                );
                return false;
            }
            let remaining = timeout - elapsed;
            let _ = tokio::time::timeout(remaining.min(Duration::from_secs(1)), notify.notified()).await;
        }

        // Phase B: wait for all registered processors to become ready.
        let remaining = timeout.saturating_sub(Instant::now().saturating_duration_since(start));
        let all_kinds = registry.all_kinds();
        let ready = registry.wait_kinds_ready(&all_kinds, remaining).await;
        if !ready {
            tracing::error!(
                component = component,
                timeout_secs = timeout_secs,
                not_ready = ?registry.not_ready_kinds(),
                "Timeout waiting for all processors"
            );
        }
        ready
    }

    // ==================== Public proxy methods ====================

    /// Check whether this center is ready to serve requests.
    pub fn is_ready(&self) -> bool {
        self.runtime.processor_registry.is_all_ready() && self.config_sync_server.read().is_some()
    }

    /// Get the `ConfigSyncServer` (returns `None` if not yet ready).
    pub fn config_sync_server(&self) -> Option<Arc<ConfigSyncServer>> {
        self.config_sync_server.read().clone()
    }

    /// Get the shared `ControllerRuntime`.
    pub fn runtime(&self) -> Arc<ControllerRuntime> {
        self.runtime.clone()
    }

    // ==================== Lifecycle ====================

    /// Run the shared controller lifecycle loop.
    ///
    /// # Parameters
    ///
    /// - `shutdown_handle`: The top-level shutdown handle for this center instance.
    /// - `component`: A `'static` string used as the `component` field in every log line.
    /// - `make_handle`: A synchronous closure that spawns the backend-specific controller
    ///   and returns its `JoinHandle`. Receives the iteration-scoped shutdown signal,
    ///   the shared runtime, a oneshot sender for fatal errors, and the task scope
    ///   that must own every resource-controller and worker descendant.
    pub async fn run_lifecycle(
        &self,
        shutdown_handle: ShutdownHandle,
        component: &'static str,
        make_handle: impl Fn(
            ShutdownSignal,
            Arc<ControllerRuntime>,
            oneshot::Sender<String>,
            LocalTaskScope,
        ) -> JoinHandle<()>,
    ) -> Result<()> {
        self.run_lifecycle_gated(shutdown_handle, component, None, make_handle)
            .await
    }

    /// Run the shared controller lifecycle loop with an optional leadership gate.
    ///
    /// This is the gated variant of [`CenterBase::run_lifecycle`]. When
    /// `leadership` is `Some`, each iteration blocks at the top of the loop until
    /// the handle reports leadership, and a mid-term loss of leadership tears the
    /// iteration down and re-parks at the gate. When `leadership` is `None` the
    /// gate is a no-op — the unconditional-leader path used by FileSystem mode
    /// (K8s mode never calls this path at all). See spec §5.
    ///
    /// # Parameters
    ///
    /// - `shutdown_handle`: The top-level shutdown handle for this center instance.
    /// - `component`: A `'static` string used as the `component` field in every log line.
    /// - `leadership`: Optional leadership handle. `None` = unconditional leader.
    /// - `make_handle`: A synchronous closure that spawns the backend-specific controller
    ///   and returns its `JoinHandle`. Receives the iteration-scoped shutdown signal,
    ///   the shared runtime, a oneshot sender for fatal errors, and the task scope
    ///   that must own every resource-controller and worker descendant.
    pub async fn run_lifecycle_gated(
        &self,
        shutdown_handle: ShutdownHandle,
        component: &'static str,
        leadership: Option<LeaderHandle>,
        make_handle: impl Fn(
            ShutdownSignal,
            Arc<ControllerRuntime>,
            oneshot::Sender<String>,
            LocalTaskScope,
        ) -> JoinHandle<()>,
    ) -> Result<()> {
        self.set_shutdown_handle(shutdown_handle.clone());
        let mut budget = FailureBudget::new();
        let mut ever_served = false;
        let mut global_shutdown = shutdown_handle.signal();
        let mut term = leadership.as_ref().map(LeaderHandle::subscribe);

        loop {
            if shutdown_handle.is_shutdown() {
                return Ok(());
            }

            // 0. Leadership gate (spec §5). `None` ⇒ unconditional leader
            // (FileSystem mode; K8s never calls this path at all). When `Some`,
            // park here until this node is the leader, letting shutdown break out.
            if let Some(rx) = &mut term {
                tokio::select! {
                    biased;
                    _ = global_shutdown.wait() => return Ok(()),
                    leader = rx.wait_for(|leader| *leader) => { drop(leader?); }
                }
            }

            // Iteration-specific shutdown and descendant ownership.
            let iteration_shutdown = ShutdownHandle::new();
            let scope = LocalTaskScope::default();

            // Backend failures share the same teardown barrier.
            let (error_tx, mut error_rx) = oneshot::channel::<String>();

            // Spawn the backend-specific controller.
            let handle = make_handle(
                iteration_shutdown.signal(),
                self.runtime.clone(),
                error_tx,
                scope.clone(),
            );
            self.set_controller_handle(handle);

            // Initialization is part of the iteration: shutdown, leadership
            // loss, and backend failure can interrupt it as well as serving.
            let mut ready_since = None;
            let initialize_and_serve = async {
                if !self.wait_registry_ready(component).await {
                    return LoopAction::Error(
                        "readiness deadline expired before resource initialization completed".into(),
                    );
                }
                run_post_cache_ready_revalidations(self.runtime.clone()).await;
                let config_sync_server = Arc::new(ConfigSyncServer::new());
                let no_sync_kinds = crate::config::get_no_sync_kinds();
                let no_sync_refs: Vec<&str> = no_sync_kinds.iter().map(|s| s.as_str()).collect();
                config_sync_server.register_all(self.runtime.processor_registry.all_watch_objs(&no_sync_refs));
                self.set_config_sync_server(Some(config_sync_server), component);
                ready_since = Some(Instant::now());
                ever_served = true;
                tracing::info!(
                    component = component,
                    "ConfigSyncServer is ready, gRPC services can process requests"
                );
                if leadership.as_ref().is_none_or(|leader| leader.is_leader()) {
                    crate::services::credential_manager::start_memory_credential_manager_service(self.runtime.clone());
                }
                std::future::pending::<LoopAction>().await
            };
            let action = tokio::select! {
                biased;
                _ = global_shutdown.wait() => LoopAction::Shutdown,
                _ = term_ended(&mut term) => LoopAction::LeadershipLost,
                result = &mut error_rx => {
                    match result {
                        Ok(msg) => LoopAction::Error(msg),
                        Err(_) if global_shutdown.is_shutdown() => LoopAction::Shutdown,
                        Err(_) => LoopAction::Error("Backend controller error channel closed unexpectedly".to_string()),
                    }
                },
                action = initialize_and_serve => action,
            };

            let served_stably = ran_stably(ready_since, Instant::now());
            // Stop the controller for this iteration.
            iteration_shutdown.shutdown();
            crate::services::credential_manager::stop_credential_manager_service();

            // No task from this iteration may mutate the runtime after reset.
            self.stop_iteration(&scope, component).await;
            if shutdown_handle.is_shutdown() {
                return Ok(());
            }

            // A term transition during drain also supersedes a child failure.
            let action = if term.as_ref().is_some_and(|rx| matches!(rx.has_changed(), Ok(true))) {
                LoopAction::LeadershipLost
            } else {
                action
            };
            let failure = match action {
                LoopAction::Shutdown => return Ok(()),
                LoopAction::LeadershipLost => {
                    budget.reset();
                    tracing::info!(component, "Leadership term ended; returning to the election gate");
                    continue;
                }
                LoopAction::Error(msg) => msg,
            };
            if !ever_served {
                anyhow::bail!("resource controller initialization failed: {failure}");
            }
            match budget.on_failure(served_stably) {
                FailureAction::Retry(delay) => {
                    tracing::warn!(
                        component,
                        error = %failure,
                        backoff_secs = delay.as_secs(),
                        "Retrying failed configuration service generation"
                    );
                    tokio::select! {
                        biased;
                        _ = global_shutdown.wait() => return Ok(()),
                        _ = term_ended(&mut term) => budget.reset(),
                        _ = tokio::time::sleep(delay) => {},
                    }
                }
                FailureAction::GiveUp => {
                    tracing::error!(
                        component,
                        error = %failure,
                        "Configuration service recovery budget exhausted; shutting down"
                    );
                    shutdown_handle.shutdown();
                    return Ok(());
                }
            }
        }
    }
}

impl Default for CenterBase {
    fn default() -> Self {
        Self::new(Duration::from_secs(
            crate::config::conf_center::readiness::DEFAULT_CACHE_READY_DEADLINE_SECS,
        ))
    }
}

/// Action returned by the `run_lifecycle` select loop.
enum LoopAction {
    Shutdown,
    Error(String),
    LeadershipLost,
}

/// The election owner publishes at term start and end. A new watch version
/// after admission retires that term even if a quick re-election already won.
async fn term_ended(term: &mut Option<tokio::sync::watch::Receiver<bool>>) {
    match term {
        Some(rx) => {
            let _ = rx.changed().await;
        }
        None => std::future::pending().await,
    }
}

// ============================================================================
// LocalControllerBackend — shared abstraction for FileSystem and Etcd backends
// ============================================================================

pub(super) type WorkerStarted = oneshot::Sender<tokio_util::task::AbortOnDropHandle<()>>;

/// Observe the worker independently of the event loop, including while that
/// loop is suspended in status IO. InitDone hands off the sole worker once.
pub(super) async fn supervise_worker<F: std::future::Future<Output = Result<()>>>(
    kind: &'static str,
    mut shutdown: Option<ShutdownSignal>,
    run_events: impl FnOnce(WorkerStarted) -> F,
) -> Result<()> {
    let (start, started) = oneshot::channel();
    let events = run_events(start);
    let stop = async {
        match &mut shutdown {
            Some(signal) => signal.wait().await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(events, stop);
    let mut worker = tokio::select! {
        biased;
        _ = &mut stop => return Ok(()),
        result = &mut events => return result,
        worker = started => worker.map_err(|_| anyhow::anyhow!("Required {kind} worker was not started"))?,
    };
    tokio::select! {
        biased;
        _ = &mut stop => {
            if tokio::time::timeout(Duration::from_secs(5), &mut worker).await.is_err() {
                worker.abort();
                let _ = worker.await;
            }
            Ok(())
        }
        _ = &mut worker => anyhow::bail!("Required {kind} worker stopped unexpectedly"),
        result = &mut events => result,
    }
}

/// Join handles observe exits; the iteration tracker still drains the actual
/// tasks before the runtime is reset. Dropping the set aborts its children.
#[derive(Default)]
struct RequiredControllers {
    children: futures::stream::FuturesUnordered<futures::future::BoxFuture<'static, anyhow::Error>>,
}

impl RequiredControllers {
    fn insert(&mut self, kind: &'static str, handle: JoinHandle<Result<()>>) {
        let child = tokio_util::task::AbortOnDropHandle::new(handle);
        self.children.push(Box::pin(async move {
            match child.await {
                Ok(Err(error)) => error.context(format!("Required {kind} controller failed")),
                _ => anyhow::anyhow!("Required {kind} controller stopped unexpectedly"),
            }
        }));
    }

    async fn during<T>(&mut self, operation: impl std::future::Future<Output = T>) -> Result<T> {
        use futures::StreamExt;
        tokio::select! {
            biased;
            Some(error) = self.children.next(), if !self.children.is_empty() => Err(error),
            result = operation => Ok(result),
        }
    }
}

/// Supervise children from the first registration through the watcher runtime.
pub(super) async fn run_local_controllers<B: LocalControllerBackend>(
    backend: &B,
    shutdown_signal: ShutdownSignal,
    runtime: Arc<ControllerRuntime>,
    component: &'static str,
    controller_name: &str,
    watch: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let mut stop = shutdown_signal.clone();
    let run = async {
        let mut children = spawn_all_controllers(backend, shutdown_signal, runtime, component, controller_name).await?;
        children.during(watch).await?
    };
    tokio::select! {
        biased;
        _ = stop.wait() => Ok(()),
        result = run => result,
    }
}

/// A backend that can subscribe to resource-kind events and launch per-kind
/// resource controllers.
///
/// Implemented by `EtcdControllerBackend` and `FileSystemControllerBackend`
/// to allow [`spawn_all_controllers`] to work with either backend without
/// duplicating the 20-resource spawn list.
#[async_trait]
pub trait LocalControllerBackend: Send + Sync {
    /// The event-receiver type produced by [`LocalControllerBackend::subscribe`].
    ///
    /// Different for each backend:
    /// - Etcd: `mpsc::Receiver<EtcdEvent>`
    /// - FileSystem: `mpsc::Receiver<FileSystemEvent<String>>`
    type EventReceiver: Send + 'static;

    /// Subscribe to events for a resource kind, returning a channel receiver.
    ///
    /// Must be called before the watcher's `dispatch_init` starts sending events.
    async fn subscribe(&self, kind: &'static str) -> Self::EventReceiver;

    /// Take one full snapshot of backend state (etcd: single-revision prefix
    /// list; FS: directory scan + atomic registry swap). Stores only — emits no
    /// events. Called once before any `dispatch_init`.
    async fn prime(&self) -> Result<()>;

    /// Dispatch `Init` / `InitApply` / `InitDone` to exactly these
    /// already-subscribed kinds, from the snapshot captured by `prime`.
    async fn dispatch_init(&self, kinds: &[&'static str]) -> Result<()>;

    /// Construct and spawn the per-kind resource controller.
    ///
    /// The handler is already embedded in `processor`; `K` determines the
    /// concrete controller type used by each backend.
    fn launch<K>(
        &self,
        kind: &'static str,
        processor: Arc<ResourceProcessor<K>>,
        event_rx: Self::EventReceiver,
        shutdown_signal: ShutdownSignal,
    ) -> JoinHandle<Result<()>>
    where
        K: ResourceMeta + Resource + Clone + Send + Sync + Debug + Serialize + DeserializeOwned + 'static;
}

/// Create a `ResourceProcessor`, register it, subscribe to the backend, and
/// launch the per-kind controller — all in one step.
pub async fn spawn<K, H, B>(
    kind: &'static str,
    handler: H,
    backend: &B,
    shutdown_signal: ShutdownSignal,
    runtime: Arc<ControllerRuntime>,
) -> JoinHandle<Result<()>>
where
    K: ResourceMeta + Resource + Clone + Send + Sync + Debug + Serialize + DeserializeOwned + 'static,
    H: ProcessorHandler<K> + 'static,
    B: LocalControllerBackend,
{
    let capacity = crate::config::get_cache_capacity(kind);
    let processor = Arc::new(ResourceProcessor::new(
        kind,
        capacity,
        Arc::new(handler),
        runtime.clone(),
    ));

    runtime.processor_registry.register(processor.clone());

    let event_rx = backend.subscribe(kind).await;

    backend.launch::<K>(kind, processor, event_rx, shutdown_signal)
}

/// Spawn all resource controllers in provider, Gateway, then dependent phases.
///
/// This is the single authoritative resource list shared by both the Etcd and
/// FileSystem controller implementations.  Editing this function is the only
/// place needed when adding or removing a resource type from either backend.
///
/// # Phase ordering
///
/// - **Providers**: GatewayClass, Secret, ConfigMap, ReferenceGrant, Service,
///   EndpointSlice, and EdgionConfigData.
/// - **Gateway**: starts only after every provider is ready.
/// - **Dependents**: start only after Gateway is ready.
async fn spawn_all_controllers<B: LocalControllerBackend>(
    backend: &B,
    shutdown_signal: ShutdownSignal,
    runtime: Arc<ControllerRuntime>,
    component: &'static str,
    controller_name: &str,
) -> Result<RequiredControllers> {
    let mut controllers = RequiredControllers::default();
    // Collects the kind name of every spawned controller, in spawn order.
    // Sliced at phase boundaries below.
    let mut spawned_kinds: Vec<&'static str> = Vec::new();

    // Helper macro: reduces the per-resource boilerplate inside this function.
    macro_rules! do_spawn {
        ($K:ty, $handler:expr) => {
            spawned_kinds.push(stringify!($K));
            let handle = controllers
                .during(spawn::<$K, _, B>(
                    stringify!($K),
                    $handler,
                    backend,
                    shutdown_signal.clone(),
                    runtime.clone(),
                ))
                .await?;
            controllers.insert(stringify!($K), handle);
        };
    }

    // Snapshot backend state once, up front, before any dispatch.
    backend.prime().await?;

    // ==================== Phase 1: Provider Resources ====================
    tracing::info!(component = component, "Phase 1: Spawning provider resource controllers");

    for_each_provider_core_resource!(do_spawn, controller_name);

    tracing::info!(component = component, "Registering EndpointSlice provider controller");
    do_spawn!(EndpointSlice, EndpointSliceHandler::new());

    let provider_count = spawned_kinds.len();
    let provider_kinds: Vec<&'static str> = spawned_kinds[..provider_count].to_vec();
    tracing::info!(
        component = component,
        count = provider_count,
        "Provider controllers spawned, dispatching init"
    );

    controllers.during(backend.dispatch_init(&provider_kinds)).await??;

    // Phase waits are unbounded: the center's `cache_ready_deadline_secs`
    // readiness wait is the single startup bound and tears this task down.
    controllers
        .during(runtime.processor_registry.wait_kinds_ready_unbounded(&provider_kinds))
        .await?;
    tracing::info!(component = component, "Phase 1 complete: all providers ready");

    // ==================== Phase 2: Gateway ====================
    tracing::info!(component = component, "Phase 2: Spawning Gateway controller");
    do_spawn!(Gateway, GatewayHandler::new(None, None));
    let gateway_count = spawned_kinds.len();
    let gateway_kinds: Vec<&'static str> = spawned_kinds[provider_count..gateway_count].to_vec();
    controllers.during(backend.dispatch_init(&gateway_kinds)).await??;
    controllers
        .during(runtime.processor_registry.wait_kinds_ready_unbounded(&gateway_kinds))
        .await?;
    tracing::info!(component = component, "Phase 2 complete: Gateway ready");

    // ==================== Phase 3: Dependent Resources ====================
    tracing::info!(
        component = component,
        "Phase 3: Spawning dependent resource controllers"
    );
    for_each_dependent_resource!(do_spawn, controller_name);

    let dependent_kinds: Vec<&'static str> = spawned_kinds[gateway_count..].to_vec();
    controllers.during(backend.dispatch_init(&dependent_kinds)).await??;

    tracing::info!(
        component = component,
        provider_count = provider_count,
        gateway_count = gateway_count - provider_count,
        dependent_count = spawned_kinds.len() - gateway_count,
        total = spawned_kinds.len(),
        "All resource controllers spawned"
    );

    runtime.processor_registry.mark_registration_complete();

    Ok(controllers)
}

#[cfg(test)]
#[path = "../../../tests/unit/conf_mgr/conf_center/non_kube_common_test.rs"]
mod tests;
