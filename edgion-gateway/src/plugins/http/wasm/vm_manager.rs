//! One shared JIT engine and independently owned plugin runtimes.
//! Each runtime publishes its own instance pool, shared data, and tick task.
//!
//! Design:
//! - One global `Engine`, built once behind a `OnceLock`, using the pooling
//!   allocator (`InstanceAllocationStrategy::Pooling`) for fast per-request
//!   instantiation and epoch interruption (`epoch_interruption(true)`). An
//!   owned background thread increments the engine epoch every
//!   `EPOCH_TICK_MS`; each lease sets a deadline derived from the config's
//!   `timeout_ms` before running guest code, so a stuck/looping guest traps
//!   instead of hanging a worker thread. Dropping a test manager stops and
//!   joins its ticker so its Engine and pooling mappings can be released.
//! - Each plugin owns one load slot. Each slot publishes
//!   its last-known-good entry through an `ArcSwapOption`, while an async
//!   mutex serializes only the initial load / failure state. Concurrent
//!   `get_or_load` callers for a cold plugin share one in-flight compile.
//!   OCI `Always` refresh runs in the background and never makes readers
//!   wait for registry IO or compilation. A cold-load error is cached for
//!   `LOAD_RETRY_SECS` so a broken source doesn't get hammered on every
//!   request; after that window it is retried.
//! - Bytecode fetch supports `file` (read relative to the gateway work dir),
//!   `inline` (base64), `url` (plain `reqwest::get` with a fixed timeout,
//!   200-only), and `oci` (pulled via `super::oci::fetch_oci_bytes`, which is
//!   memory-cache-first; see `oci::cache` for bounded artifact retention). An `oci`
//!   source with `pullPolicy: Always` is re-checked against the registry at
//!   most every `OCI_ALWAYS_RECHECK_SECS`: request and response paths can
//!   claim one background refresh with lock-free checks. An unchanged digest
//!   keeps the cached entry; a changed digest is fully loaded before an
//!   atomic swap; and any refresh failure keeps the loaded module. When
//!   `sha256` is configured it is verified before compilation, covering
//!   OCI-fetched bytes too; a mismatch is a load error (never compiled).
//! - The optional SHA-256 check, compatibility analysis, and Wasmtime
//!   compilation run in that order inside one `spawn_blocking` task. Analysis
//!   rejects malformed/component binaries, unsupported or mixed ABI markers,
//!   and imports/hooks outside the exact host profile. All three operations
//!   may scan the full module and must not block the async executor.
//! - Per module: a `Linker` gets the proxy-wasm host functions registered
//!   via `host_abi::add_to_linker`, then
//!   `linker.define_unknown_imports_as_traps(&module)` is called *after* —
//!   compatibility analysis has already rejected unknown imports, but the trap
//!   linker remains defense in depth. It must come after `add_to_linker` so
//!   real host functions win. The resulting `InstancePre` is stored on
//!   `ModuleEntry` so new instances are cheap to spin up.
//! - Instance init sequence (`ModuleEntry::new_vm`): instantiate from
//!   `InstancePre` → optional `_initialize`/`_start` → optional
//!   `proxy_on_context_create(ROOT_CONTEXT_ID, 0)` → `proxy_on_vm_start` →
//!   `proxy_on_configure`. The last two proxy-wasm hooks return an i32 bool;
//!   `0` is treated as an init failure (not just a trap).
//! - Pool: `parking_lot::Mutex<Vec<PooledVm>>` bounded by
//!   `instance_pool_size`. `acquire` pops a warm VM or creates one fresh from
//!   `InstancePre`. `VmLease::drop` returns a *healthy* VM to the pool (up to
//!   capacity); a poisoned (trapped) or over-capacity VM is simply dropped,
//!   freeing its pooling-allocator slot.

#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
pub(crate) mod artifacts;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::OwnedSemaphorePermit;
use wasmtime::{
    Config, Engine, InstanceAllocationStrategy, InstancePre, Linker, Module, PoolingAllocationConfig, Store,
};

use super::callout::resolve_callouts_on;
use super::host_abi::{self, HostState, WasmPhase};
use super::shared_data::SharedData;
use crate::observe::metrics::registry::{
    record_wasm_compile_duration, record_wasm_hook_duration, record_wasm_instance_discard,
    record_wasm_instance_instantiate, record_wasm_module_load, record_wasm_trap, wasm_module_metrics,
    wasm_pool_size_contribution, WasmModuleMetrics,
};
use crate::plugins::runtime::task_scope::{PluginTaskHandle, PluginTaskOwner};
use edgion_common::link_sys_core::outbound_tls::GlobalOutboundTlsSnapshot;
use edgion_common::startup::catch_redacted_panic;
use edgion_resources::plugin_configs::{WasmConfig, WasmSourceSpec};
use edgion_resources::{resources::refs::plugin_fields::BoundPluginEntry, EdgionPlugin};

/// How often the background thread bumps the engine epoch. Guest deadlines
/// are expressed in multiples of this tick.
const EPOCH_TICK_MS: u64 = 10;

/// Per-chunk execution budget for bound response observers.
pub(super) fn response_body_timeout_ms(timeout_ms: u64) -> u64 {
    (timeout_ms / 10).max(10)
}
/// How long a load error is cached before a fresh `get_or_load` retries the
/// source instead of returning the cached failure immediately.
const LOAD_RETRY_SECS: u64 = 30;
/// Minimum interval between manifest re-resolutions for an OCI source with
/// `pullPolicy: Always`. Bounds registry traffic on hot request paths.
const OCI_ALWAYS_RECHECK_SECS: u64 = 60;
/// proxy-wasm root context id (id 1 is reserved for the VM-wide context that
/// owns `on_vm_start`/`on_configure`; per-request contexts start above it).
const ROOT_CONTEXT_ID: i32 = 1;
/// Fixed timeout for `url`-sourced bytecode fetches when the config carries
/// no `source.fetch.timeoutMs` override.
const URL_FETCH_TIMEOUT_SECS: u64 = 10;
/// Hard cap on module bytes loaded from file or URL sources. This matches the
/// OCI blob/extracted-module caps and the CLI inspector cap.
const MAX_MODULE_BYTES: usize = 64 * 1024 * 1024;
/// Floor for guest-requested tick periods (busy-loop protection).
const MIN_TICK_PERIOD_MS: u64 = 100;
/// Stable failure returned when Rust host code unwinds through Wasmtime.
/// Panic payloads may contain request or configuration data and are never
/// propagated to callers.
const WASM_HOST_PANIC_ERROR: &str = "wasm host call panicked";
const PRELOAD_TASK: usize = 0;
const REFRESH_TASK: usize = 1;

use super::admission::instance_permits;

/// Run one synchronous Wasmtime guest boundary under the process-wide panic
/// redaction policy. Ordinary Wasmtime and host-function errors retain their
/// existing shape; only a Rust unwind is replaced with the fixed error above.
fn run_guest_boundary<T>(call: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match catch_redacted_panic(call) {
        Ok(result) => result,
        Err(_) => Err(WASM_HOST_PANIC_ERROR.to_string()),
    }
}

fn add_production_host_abi(linker: &mut Linker<HostState>) -> Result<(), String> {
    host_abi::add_to_linker(linker).map_err(|e| format!("linker setup: {e}"))
}

/// Process-wide engine and epoch ticker shared by independent plugin runtimes.
pub fn global_vm_manager() -> &'static WasmVmManager {
    static GLOBAL: OnceLock<WasmVmManager> = OnceLock::new();
    GLOBAL.get_or_init(WasmVmManager::new)
}

type SharedLoadSlot = Arc<LoadSlot>;

/// One plugin-owned slot. Readers never take `state`: a fully initialized,
/// last-known-good module is published independently and remains available
/// throughout an OCI registry re-check, download, compile, or init failure.
struct LoadSlot {
    published: ArcSwapOption<ModuleEntry>,
    state: tokio::sync::Mutex<LoadState>,
    /// Monotonic process-relative millisecond deadline for an OCI `Always`
    /// re-check. `u64::MAX` disables refresh for cold/non-Always entries.
    refresh_due_ms: AtomicU64,
    /// Single-flight claim for the background refresh task on module lookup.
    refresh_in_flight: AtomicBool,
    /// Effective OCI policy, resolved once when the plugin-owned slot is
    /// created. Hot-path lookups never parse the image ref.
    refresh_always: bool,
    /// Single-flight claim for best-effort preload tasks. The cold-load state
    /// mutex still serializes actual loads; claim before spawning a waiter.
    preload_in_flight: AtomicBool,
    /// Earliest monotonic time at which a failed cold load may be preloaded
    /// again. Checked before task creation, so the negative-cache window does
    /// not create no-op tasks.
    load_retry_due_ms: AtomicU64,
}

impl LoadSlot {
    fn new(refresh_always: bool) -> Self {
        Self {
            published: ArcSwapOption::empty(),
            state: tokio::sync::Mutex::new(LoadState::NotLoaded),
            refresh_due_ms: AtomicU64::new(u64::MAX),
            refresh_in_flight: AtomicBool::new(false),
            refresh_always,
            preload_in_flight: AtomicBool::new(false),
            load_retry_due_ms: AtomicU64::new(0),
        }
    }

    fn try_claim_refresh(self: &Arc<Self>) -> Option<RefreshClaimGuard> {
        self.refresh_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| RefreshClaimGuard { slot: self.clone() })
    }

    fn try_claim_preload(self: &Arc<Self>) -> Option<PreloadClaimGuard> {
        self.preload_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| PreloadClaimGuard { slot: self.clone() })
    }
}

/// Cancellation-safe ownership of one refresh claim. Tokio task abort,
/// runtime shutdown, panic, and every early return all release the claim.
struct RefreshClaimGuard {
    slot: SharedLoadSlot,
}

impl Drop for RefreshClaimGuard {
    fn drop(&mut self) {
        self.slot.refresh_in_flight.store(false, Ordering::Release);
    }
}

/// Cancellation-safe ownership of one preload task claim.
struct PreloadClaimGuard {
    slot: SharedLoadSlot,
}

impl Drop for PreloadClaimGuard {
    fn drop(&mut self) {
        self.slot.preload_in_flight.store(false, Ordering::Release);
    }
}

/// One plugin instance's normalized callout authorization.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CalloutGrant {
    pub allowlist: Arc<[String]>,
    pub timeout_ms: u64,
}

impl CalloutGrant {
    /// Disable callouts for this plugin runtime.
    pub fn none() -> Self {
        CalloutGrant {
            allowlist: Arc::from(Vec::new()),
            timeout_ms: 0,
        }
    }
}

/// Immutable authorization owned by exactly one plugin runtime.
struct TickCalloutState {
    grant: CalloutGrant,
    #[cfg(test)]
    active_tick_tasks: AtomicUsize,
}

impl TickCalloutState {
    fn new(grant: CalloutGrant) -> Self {
        Self {
            grant,
            #[cfg(test)]
            active_tick_tasks: AtomicUsize::new(0),
        }
    }
}

#[cfg(test)]
include!("../../../../tests/support/plugins/http/wasm/vm_manager_test/239_struct_item.rs");
#[cfg(test)]
include!("../../../../tests/support/plugins/http/wasm/vm_manager_test/243_impl_item.rs");
#[cfg(test)]
include!("../../../../tests/support/plugins/http/wasm/vm_manager_test/250_impl_item.rs");

enum LoadState {
    NotLoaded,
    Loaded {
        /// OCI digest bookkeeping (`Always` re-check); `None` for other sources.
        oci: Option<OciLoadedMeta>,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, thiserror::Error)]
enum LoadError {
    #[error("wasm process instance limit reached")]
    InstanceCapacity,
    #[error("{0}")]
    Module(String),
}

impl From<String> for LoadError {
    fn from(error: String) -> Self {
        Self::Module(error)
    }
}

/// Digest bookkeeping for a loaded OCI-sourced module.
struct OciLoadedMeta {
    manifest_digest: String,
}

struct PreparedModule {
    entry: Arc<ModuleEntry>,
    oci: Option<OciLoadedMeta>,
    tick_period_ms: u64,
}

/// Global engine and owned epoch ticker.
///
/// `engine` is a `Result` rather than a bare `Engine`: pooling-allocator
/// reservation can fail (e.g. a restrictive `RLIMIT_AS`), and the gateway's
/// "never crash" invariant means that failure must degrade every Wasm
/// plugin to its `load`-style `fail_mode` at request time, not panic the
/// process during `OnceLock` init.
pub struct WasmVmManager {
    engine: Result<Engine, String>,
    /// Owns the epoch thread for a successfully constructed Engine. Dropped
    /// explicitly before the Engine so no thread retains an Engine
    /// clone beyond this manager's lifetime.
    epoch_ticker: Option<EpochTicker>,
}

struct EpochTicker {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EpochTicker {
    fn spawn(engine: Engine) -> std::io::Result<Self> {
        let (stop, stopped) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("wasm-epoch-ticker".to_string())
            .spawn(move || loop {
                match stopped.recv_timeout(Duration::from_millis(EPOCH_TICK_MS)) {
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => engine.increment_epoch(),
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        // An unbounded channel send is non-blocking and wakes recv_timeout
        // immediately. Ignore shutdown races and thread panics during Drop.
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for WasmVmManager {
    fn drop(&mut self) {
        // Stop the thread before field teardown drops the manager's Engine
        // and its Engine clones.
        drop(self.epoch_ticker.take());
    }
}

impl WasmVmManager {
    fn new() -> Self {
        Self::new_with_epoch_ticker_spawner(EpochTicker::spawn)
    }

    fn new_with_epoch_ticker_spawner(spawn_epoch_ticker: impl FnOnce(Engine) -> std::io::Result<EpochTicker>) -> Self {
        let mut cfg = Config::new();
        cfg.epoch_interruption(true);
        // Shared memories bypass ResourceLimiter callbacks.
        cfg.wasm_threads(false);
        // Freeze the wasm32/64-KiB-page profile used by growth rollback:
        // these features can fail before calling the synchronous limiter.
        cfg.wasm_memory64(false);
        cfg.wasm_custom_page_sizes(false);
        // Pooling allocator: fast instantiation for per-request leases (avoids
        // mmap/munmap churn on the hot path of the on-demand allocator).
        let limits = super::admission::limits();
        let mut pooling = PoolingAllocationConfig::default();
        pooling
            .total_core_instances(limits.max_instances as u32)
            .total_memories(limits.max_instances as u32)
            .total_tables(limits.max_instances as u32)
            .table_elements(limits.max_instance_table_elements);
        cfg.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));
        let engine = match Engine::new(&cfg) {
            Ok(engine) => engine,
            Err(e) => {
                let msg = format!("wasm engine init failed: {e}");
                tracing::error!(error = %msg, "wasm engine unavailable; all Wasm plugins will fail-mode per configured failOpen");
                return WasmVmManager {
                    engine: Err(msg),
                    epoch_ticker: None,
                };
            }
        };
        // Owned epoch ticker: bounds guest execution time. One thread per
        // process (this constructor runs once via OnceLock in production;
        // tests use `new_for_test` and get a ticker that is stopped when that
        // manager is dropped). Only spawned once the engine itself is known
        // good; a failed engine has nothing for the ticker to advance.
        let epoch_ticker = match spawn_epoch_ticker(engine.clone()) {
            Ok(ticker) => ticker,
            Err(e) => {
                let msg = format!("wasm epoch ticker init failed: {e}");
                tracing::error!(error = %msg, "wasm engine unavailable; all Wasm plugins will fail-mode per configured failOpen");
                return WasmVmManager {
                    engine: Err(msg),
                    epoch_ticker: None,
                };
            }
        };
        WasmVmManager {
            engine: Ok(engine),
            epoch_ticker: Some(epoch_ticker),
        }
    }

    #[cfg(test)]
    pub fn new_for_test() -> Self {
        Self::new()
    }

    /// Test-only seam for Fix 1's engine-failure path: build a manager
    /// around a pre-baked engine `Result` (no real `Engine::new` call, no
    /// ticker thread) so a forced init failure can be exercised without
    /// depending on a real allocator-exhaustion scenario, which isn't
    /// portable to trigger in a test environment.
    #[cfg(test)]
    pub fn new_with_engine_result(engine: Result<Engine, String>) -> Self {
        WasmVmManager {
            engine,
            epoch_ticker: None,
        }
    }

    #[cfg(test)]
    fn engine(&self) -> Result<&Engine, String> {
        self.engine.as_ref().map_err(|e| e.clone())
    }

    pub fn new_runtime(
        &self,
        entry: &BoundPluginEntry<'_>,
        defaults: &GlobalOutboundTlsSnapshot,
        grant: CalloutGrant,
    ) -> Result<WasmRuntime, String> {
        let proof = super::plugin::WasmPlugin::validate_tls_entry(entry, defaults)?;
        let EdgionPlugin::Wasm(config) = entry.config() else {
            return Err("wasm TLS configuration is invalid".to_string());
        };
        // Identity failures reject publication. Crypto/client failures remain load
        // failures so the existing negative cache and failOpen policy still own them.
        let url_client = proof
            .as_ref()
            .map(|proof| prepare_url_client(config.source.fetch.as_ref(), proof, defaults));
        let mut owned_config = config.clone();
        if url_client.is_some() {
            if let Some(fetch) = owned_config.source.fetch.as_mut() {
                fetch.tls = None;
            }
        }
        let deployment = if config.artifact_refs.is_some() {
            Some(artifacts::Deployment::new(entry, config, grant.clone())?)
        } else {
            None
        };
        let tasks = PluginTaskOwner::new();
        super::oci::cache::register_owner();
        Ok(WasmRuntime {
            deployment,
            state: Arc::new(RuntimeState {
                engine: self.engine.clone(),
                config: owned_config,
                url_client,
                slot: Arc::new(LoadSlot::new(effective_oci_always(config))),
                tick_callouts: Arc::new(TickCalloutState::new(grant)),
                tasks: tasks.handle(),
            }),
            tasks,
        })
    }
}

/// One configured plugin owns its runtime. Tasks only retain `RuntimeState`.
pub struct WasmRuntime {
    pub(super) deployment: Option<Arc<artifacts::Deployment>>,
    state: Arc<RuntimeState>,
    tasks: PluginTaskOwner<2>,
}

struct RuntimeState {
    engine: Result<Engine, String>,
    config: WasmConfig,
    url_client: Option<Result<reqwest::Client, String>>,
    slot: SharedLoadSlot,
    tick_callouts: Arc<TickCalloutState>,
    tasks: PluginTaskHandle<2>,
}

impl Drop for WasmRuntime {
    fn drop(&mut self) {
        // Closing the publication gate first makes the slot stable even if a
        // cancelled compile completes later on a blocking worker.
        self.tasks.close();
        if let Some(entry) = self.state.slot.published.swap(None) {
            entry.retire();
        }
        super::oci::cache::unregister_owner();
    }
}

impl WasmRuntime {
    pub(super) fn config(&self) -> &WasmConfig {
        &self.state.config
    }

    pub fn spawn_preload(&self) {
        if self.deployment.is_none() {
            self.state.spawn_preload();
        }
    }

    pub async fn get_or_load(&self) -> Result<Arc<ModuleEntry>, String> {
        if let Some(d) = &self.deployment {
            return d.select().ok_or_else(|| "artifact unavailable".into());
        }
        self.state.get_or_load_with_linker(add_production_host_abi, None).await
    }

    #[cfg(test)]
    async fn get_or_load_with_linker<F>(&self, add_host_abi: F) -> Result<Arc<ModuleEntry>, String>
    where
        F: FnOnce(&mut Linker<HostState>) -> Result<(), String> + Send,
    {
        self.state.get_or_load_with_linker(add_host_abi, None).await
    }
}

impl RuntimeState {
    fn prepare_preload(&self) -> Option<PreloadClaimGuard> {
        if self.engine.is_err() || tokio::runtime::Handle::try_current().is_err() {
            return None;
        }
        if self.slot.published.load_full().is_some()
            || monotonic_millis() < self.slot.load_retry_due_ms.load(Ordering::Acquire)
        {
            return None;
        }
        self.slot.try_claim_preload()
    }

    fn spawn_preload(self: &Arc<Self>) {
        let Some(claim) = self.prepare_preload() else {
            return;
        };
        // Only the winner clones task inputs; response misses stay allocation-free.
        let state = self.clone();
        self.tasks.spawn(PRELOAD_TASK, async move {
            if let Err(error) = state
                .get_or_load_with_linker(add_production_host_abi, Some(&claim))
                .await
            {
                tracing::warn!(error = %error, "wasm module preload failed");
            }
        });
    }

    async fn get_or_load_with_linker<F>(
        self: &Arc<Self>,
        add_host_abi: F,
        preload: Option<&PreloadClaimGuard>,
    ) -> Result<Arc<ModuleEntry>, String>
    where
        F: FnOnce(&mut Linker<HostState>) -> Result<(), String> + Send,
    {
        let engine = self.engine.as_ref().map_err(Clone::clone)?.clone();
        if let Some(entry) = self.slot.published.load_full() {
            self.schedule_oci_refresh(entry.clone());
            return Ok(entry);
        }
        let mut prepaid = None;
        let (mut guard, preparation) = loop {
            let guard = match self.slot.state.try_lock() {
                Ok(guard) => guard,
                Err(_) => {
                    // Join an existing load without occupying a second preparation slot.
                    drop(prepaid.take());
                    self.slot.state.lock().await
                }
            };
            if let Some(entry) = self.slot.published.load_full() {
                return Ok(entry);
            }
            if let LoadState::Failed { error } = &*guard {
                if monotonic_millis() < self.slot.load_retry_due_ms.load(Ordering::Acquire) {
                    return Err(error.clone());
                }
            }
            if let Some(permit) = prepaid.take() {
                break (guard, permit);
            }
            match super::admission::try_prepare() {
                Ok(permit) => break (guard, permit),
                Err(error) if preload.is_none() => return Err(error),
                Err(_) => {
                    drop(guard);
                    prepaid = Some(super::admission::wait_to_prepare().await?);
                }
            }
        };
        let label = self.config.source.metrics_label();
        match Self::load_inner_with_linker(
            engine,
            &self.config,
            self.url_client.as_ref(),
            self.tick_callouts.clone(),
            preparation,
            add_host_abi,
        )
        .await
        {
            Ok(prepared) => self
                .tasks
                .with_active(|| {
                    self.slot.load_retry_due_ms.store(u64::MAX, Ordering::Release);
                    self.slot.refresh_due_ms.store(
                        next_oci_refresh_deadline(&self.slot, prepared.oci.is_some()),
                        Ordering::Release,
                    );
                    *guard = LoadState::Loaded { oci: prepared.oci };
                    self.slot.published.store(Some(prepared.entry.clone()));
                    prepared.entry.activate_tick(prepared.tick_period_ms);
                    record_wasm_module_load(&label, "ok");
                    prepared.entry
                })
                .ok_or_else(|| "wasm plugin runtime stopped".to_string()),
            Err(error @ LoadError::InstanceCapacity) => Err(error.to_string()),
            Err(LoadError::Module(error)) => {
                record_wasm_module_load(&label, "error");
                self.slot.load_retry_due_ms.store(
                    monotonic_millis().saturating_add(LOAD_RETRY_SECS * 1000),
                    Ordering::Release,
                );
                *guard = LoadState::Failed { error: error.clone() };
                Err(error)
            }
        }
    }

    async fn load_inner(
        engine: Engine,
        config: &WasmConfig,
        url_client: Option<&Result<reqwest::Client, String>>,
        tick_callouts: Arc<TickCalloutState>,
    ) -> Result<PreparedModule, String> {
        Self::load_inner_with_linker(
            engine,
            config,
            url_client,
            tick_callouts,
            super::admission::try_prepare()?,
            add_production_host_abi,
        )
        .await
        .map_err(|e| e.to_string())
    }

    async fn load_inner_with_linker<F>(
        engine: Engine,
        config: &WasmConfig,
        url_client: Option<&Result<reqwest::Client, String>>,
        tick_callouts: Arc<TickCalloutState>,
        preparation: Arc<OwnedSemaphorePermit>,
        add_host_abi: F,
    ) -> Result<PreparedModule, LoadError>
    where
        F: FnOnce(&mut Linker<HostState>) -> Result<(), String> + Send,
    {
        // Warmup needs an instance. Avoid fetching or compiling on every retry
        // during sustained saturation; new_vm still takes the actual permit.
        if instance_permits().available_permits() == 0 {
            return Err(LoadError::InstanceCapacity);
        }

        let (bytes, oci_meta, oci_pipeline) = match &config.source.oci {
            Some(spec) => {
                let fetched = super::oci::fetch_oci_bytes(spec, preparation.clone()).await?;
                (
                    fetched.bytes,
                    Some(OciLoadedMeta {
                        manifest_digest: fetched.manifest_digest,
                    }),
                    Some(fetched.pipeline),
                )
            }
            None => (
                super::oci::cache::ArtifactBytes::from(fetch_bytes(&config.source, url_client).await?),
                None,
                None,
            ),
        };
        let label = config.source.metrics_label();
        let expected_sha256 = config.sha256.clone();
        let compile_engine = engine.clone();
        // Hashing, full wasmparser validation/reporting, and Wasmtime
        // compilation are all CPU-bound and may process the full 64 MiB input.
        // Keep the entire ordered pipeline off Tokio worker threads. Measure
        // only Module::new inside the closure so the compile metric retains its
        // historical meaning.
        let compile = move || compile_bytes(&compile_engine, &bytes, expected_sha256);
        let (compiled, _oci_pipeline) = super::admission::prepare_blocking(&preparation, move || {
            // Keep OCI admission beside even an undelivered compiler result.
            Ok((compile(), oci_pipeline))
        })
        .await?;
        let (module, compatibility, compile_duration) = compiled?;
        record_wasm_compile_duration(&label, compile_duration.as_secs_f64() * 1000.0);
        if compatibility
            .warnings
            .iter()
            .any(|warning| warning.code == edgion_wasm::CompatibilityCode::MissingAbiMarker)
        {
            tracing::warn!("wasm module exports no proxy_abi_version_* marker; loading anyway");
        }
        initialize_guest(
            GuestInput {
                engine,
                module,
                compatibility,
                label,
                artifact: None,
            },
            config,
            tick_callouts,
            oci_meta,
            add_host_abi,
        )
    }

    fn schedule_oci_refresh(self: &Arc<Self>, old_entry: Arc<ModuleEntry>) {
        if monotonic_millis() < self.slot.refresh_due_ms.load(Ordering::Acquire) {
            return;
        }
        let Some(claim) = self.slot.try_claim_refresh() else {
            return;
        };
        if self.engine.is_err() {
            return;
        }
        let state = self.clone();
        self.tasks.spawn(REFRESH_TASK, async move {
            let _claim = claim;
            state.refresh_oci_entry(old_entry).await;
        });
    }

    async fn refresh_oci_entry(&self, old_entry: Arc<ModuleEntry>) {
        let previous_digest = {
            let guard = self.slot.state.lock().await;
            match &*guard {
                LoadState::Loaded { oci: Some(oci) } => oci.manifest_digest.clone(),
                _ => return,
            }
        };
        let Some(spec) = self.config.source.oci.as_ref() else {
            return;
        };
        let resolved_digest = match super::oci::resolve_manifest_digest(spec).await {
            Ok(digest) => digest,
            Err(error) => {
                tracing::warn!(error = %error, "wasm oci Always re-check failed; keeping the loaded module");
                finish_oci_refresh(&self.slot);
                return;
            }
        };
        if resolved_digest == previous_digest {
            finish_oci_refresh(&self.slot);
            return;
        }
        let Ok(engine) = &self.engine else {
            return;
        };
        let label = self.config.source.metrics_label();
        let prepared = match Self::load_inner(
            engine.clone(),
            &self.config,
            self.url_client.as_ref(),
            self.tick_callouts.clone(),
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                record_wasm_module_load(&label, "error");
                tracing::warn!(error = %error, "wasm oci Always refresh failed; keeping the loaded module");
                finish_oci_refresh(&self.slot);
                return;
            }
        };
        let mut state = self.slot.state.lock().await;
        self.tasks.with_active(|| {
            // No await between stopping the old task and publishing its successor.
            // A running old guest may finish its bounded call during the swap.
            old_entry.retire();
            self.slot.refresh_due_ms.store(
                next_oci_refresh_deadline(&self.slot, prepared.oci.is_some()),
                Ordering::Release,
            );
            *state = LoadState::Loaded { oci: prepared.oci };
            self.slot.published.store(Some(prepared.entry.clone()));
            prepared.entry.activate_tick(prepared.tick_period_ms);
            record_wasm_module_load(&label, "ok");
        });
    }
}

#[cfg(test)]
include!("../../../../tests/support/plugins/http/wasm/vm_manager_test/755_impl_item.rs");

/// Whether this source's effective OCI pull policy requires periodic
/// re-resolution. Admission validates the image reference; a residual parse
/// failure safely disables refresh rather than affecting an already-loaded
/// module.
fn effective_oci_pull_policy_key(config: &WasmConfig) -> &'static str {
    use edgion_resources::plugin_configs::{OciImageRef, OciPullPolicy};
    let Some(spec) = &config.source.oci else {
        return "none";
    };
    let Ok(image) = OciImageRef::parse(&spec.image) else {
        return "invalid";
    };
    match spec.effective_pull_policy(&image) {
        OciPullPolicy::Always => "always",
        OciPullPolicy::IfNotPresent => "if-not-present",
    }
}

fn effective_oci_always(config: &WasmConfig) -> bool {
    effective_oci_pull_policy_key(config) == "always"
}

/// Process-monotonic clock encoded as milliseconds for atomic deadlines.
fn monotonic_millis() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let elapsed = Instant::now()
        .saturating_duration_since(*ORIGIN.get_or_init(Instant::now))
        .as_millis();
    elapsed.min(u64::MAX as u128) as u64
}

fn next_oci_refresh_deadline(slot: &LoadSlot, has_oci_meta: bool) -> u64 {
    if has_oci_meta && slot.refresh_always {
        monotonic_millis().saturating_add(OCI_ALWAYS_RECHECK_SECS.saturating_mul(1000))
    } else {
        u64::MAX
    }
}

fn finish_oci_refresh(slot: &LoadSlot) {
    slot.refresh_due_ms
        .store(next_oci_refresh_deadline(slot, true), Ordering::Release);
}

async fn fetch_bytes(
    source: &WasmSourceSpec,
    url_client: Option<&Result<reqwest::Client, String>>,
) -> Result<Vec<u8>, String> {
    if let Some(path) = &source.file {
        // Relative paths resolve against the gateway work dir, same as other
        // file-backed configs (access log LocalFile fallback, etc.).
        let resolved = edgion_resources::work_dir().resolve(path);
        return read_file_bounded(&resolved).await;
    }
    if let Some(b64) = &source.inline {
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("decode inline wasm: {e}"))?;
        if decoded.len() > edgion_resources::plugin_configs::INLINE_WARN_DECODED_BYTES {
            tracing::warn!(
                bytes = decoded.len(),
                "large inline wasm module: every conf_sync carries it in full; prefer a file or url source"
            );
        }
        return Ok(decoded);
    }
    if let Some(url) = &source.url {
        return fetch_url_bytes(url, source.fetch.as_ref(), url_client).await;
    }
    Err("wasm source has no file/inline/url".to_string())
}

#[derive(Debug)]
enum BoundedFileReadError {
    Io(std::io::Error),
    TooLarge,
}

async fn read_file_bounded(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("read wasm file '{}': {e}", path.display()))?;
    // This metadata check cheaply rejects large and sparse files. It is only
    // an optimization: the bounded read below uses the already-open file and
    // remains authoritative if the file grows after this check.
    let metadata = file
        .metadata()
        .await
        .map_err(|e| format!("read wasm file '{}': {e}", path.display()))?;
    if metadata.len() > MAX_MODULE_BYTES as u64 {
        return Err(module_too_large_error());
    }
    let initial_capacity = usize::try_from(metadata.len())
        .unwrap_or(MAX_MODULE_BYTES)
        .min(MAX_MODULE_BYTES);
    match read_open_file_bounded(file, initial_capacity, MAX_MODULE_BYTES).await {
        Ok(bytes) => Ok(bytes),
        Err(BoundedFileReadError::TooLarge) => Err(module_too_large_error()),
        Err(BoundedFileReadError::Io(error)) => Err(format!("read wasm file '{}': {error}", path.display())),
    }
}

async fn read_open_file_bounded<R>(
    reader: R,
    initial_capacity: usize,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedFileReadError>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt as _;

    let mut bytes = Vec::with_capacity(initial_capacity.min(max_bytes));
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX).saturating_add(1);
    reader
        .take(limit)
        .read_to_end(&mut bytes)
        .await
        .map_err(BoundedFileReadError::Io)?;
    if bytes.len() > max_bytes {
        return Err(BoundedFileReadError::TooLarge);
    }
    Ok(bytes)
}

fn module_too_large_error() -> String {
    format!("wasm module exceeds {MAX_MODULE_BYTES} bytes")
}

/// Bound on concurrently in-flight URL/OCI fetches across all plugins.
/// Each plugin serializes its own cold loads; this also caps fetches from
/// independent plugins, including plugins configured with the same URL.
pub(super) fn url_fetch_permits() -> &'static tokio::sync::Semaphore {
    static PERMITS: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    PERMITS.get_or_init(|| tokio::sync::Semaphore::new(4))
}

/// Fetch `url` with the optional `source.fetch` hardening: custom TLS
/// (CA/mTLS via controller-resolved Secrets), an `Authorization` header from
/// a resolved Secret, per-attempt timeout, and retry with exponential
/// backoff. Retry policy is fixed: transport errors and 5xx responses retry;
/// 4xx never does (an auth failure will not heal, and retrying it only
/// floods the artifact repository's logs). Total failure surfaces one error
/// to `get_or_load`, which negative-caches it for `LOAD_RETRY_SECS`.
fn prepare_url_client(
    fetch: Option<&edgion_resources::plugin_configs::WasmFetchSpec>,
    proof: &edgion_common::link_sys_core::outbound_tls::ValidatedLocalTlsSelection<'_>,
    defaults: &GlobalOutboundTlsSnapshot,
) -> Result<reqwest::Client, String> {
    use crate::link_sys::http_client::{
        build_outbound_client_with_tls_selection, OutboundClientConfig, OutboundRedirect,
    };
    use crate::plugins::http::common::outbound::egress::{
        default_block_private, egress_dns_cache_ttl, EgressPolicy, EgressResolver,
    };
    use edgion_common::dns::ResolverSpec;

    let timeout = Duration::from_millis(fetch.map(|f| f.timeout_ms).unwrap_or(URL_FETCH_TIMEOUT_SECS * 1000));
    // Build the fetch client through the shared outbound policy: redirect-Deny
    // (a followed redirect is an SSRF surface — and would forward the resolved
    // Authorization header on a same-host https->http downgrade) plus an
    // `EgressResolver` that classifies the exact IPs reqwest connects to,
    // closing the DNS-rebinding window on the artifact-repo hostname. The
    // per-attempt `.timeout(timeout)` below still governs the configured budget.
    let egress: Arc<dyn reqwest::dns::Resolve> = Arc::new(EgressResolver::new(
        ResolverSpec::System,
        EgressPolicy {
            block_private: default_block_private(),
        },
        egress_dns_cache_ttl(),
    ));
    build_outbound_client_with_tls_selection(
        OutboundClientConfig {
            pool_max_idle_per_host: Some(4),
            connect_timeout: Some(Duration::from_secs(5)),
            total_timeout: Some(timeout),
            redirect: OutboundRedirect::Deny,
            disable_proxy: true,
            tls_context: Some("WasmFetch"),
            dns_resolver: Some(egress),
            ..Default::default()
        },
        proof,
        defaults,
    )
    .map_err(|e| format!("wasm fetch client: {e}"))
}

async fn fetch_url_bytes(
    url: &str,
    fetch: Option<&edgion_resources::plugin_configs::WasmFetchSpec>,
    url_client: Option<&Result<reqwest::Client, String>>,
) -> Result<Vec<u8>, String> {
    fetch_url_bytes_with_permits(url_fetch_permits(), url, fetch, url_client).await
}

async fn fetch_url_bytes_with_permits(
    permits: &tokio::sync::Semaphore,
    url: &str,
    fetch: Option<&edgion_resources::plugin_configs::WasmFetchSpec>,
    url_client: Option<&Result<reqwest::Client, String>>,
) -> Result<Vec<u8>, String> {
    fetch_url_round(permits, url, fetch, url_client)
        .await
        .map_err(|e| match e {
            FetchFailure::Stop(message) | FetchFailure::Retry(message) => message,
        })
}

enum FetchFailure {
    Stop(String),
    Retry(String),
}
impl From<String> for FetchFailure {
    fn from(message: String) -> Self {
        Self::Stop(message)
    }
}
impl From<&str> for FetchFailure {
    fn from(message: &str) -> Self {
        Self::Stop(message.to_owned())
    }
}

async fn fetch_url_round(
    permits: &tokio::sync::Semaphore,
    url: &str,
    fetch: Option<&edgion_resources::plugin_configs::WasmFetchSpec>,
    url_client: Option<&Result<reqwest::Client, String>>,
) -> Result<Vec<u8>, FetchFailure> {
    let timeout = Duration::from_millis(fetch.map(|f| f.timeout_ms).unwrap_or(URL_FETCH_TIMEOUT_SECS * 1000));
    let client = url_client
        .ok_or_else(|| "wasm fetch client was not prepared".to_string())?
        .as_ref()
        .map_err(Clone::clone)?;

    let url = reqwest::Url::parse(url).map_err(|_| "invalid Wasm source URL")?;
    super::admit_configured_destination(&url)?;
    let auth_header = match fetch {
        Some(f) if f.auth_header_secret_ref.is_some() => match &f.resolved_auth_header {
            Some(v) => Some(v.clone()),
            // Fail the load rather than silently fetching unauthenticated:
            // the controller has not (yet) resolved the referenced Secret.
            None => return Err("wasm fetch auth header secret not resolved".into()),
        },
        _ => None,
    };

    let attempts = fetch.and_then(|f| f.retry.as_ref()).map(|r| r.attempts).unwrap_or(1);
    let backoff_ms = fetch.and_then(|f| f.retry.as_ref()).map(|r| r.backoff_ms).unwrap_or(0);

    let mut last_error = FetchFailure::Stop(String::new());
    for attempt in 0..attempts {
        if attempt > 0 {
            let delay = backoff_ms.saturating_mul(1u64 << (attempt - 1).min(10));
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let permit = permits
            .acquire()
            .await
            .map_err(|_| "wasm fetch semaphore closed".to_string())?;
        let mut req = client.get(url.clone()).timeout(timeout);
        if let Some(auth) = &auth_header {
            req = req.header(reqwest::header::AUTHORIZATION, auth.clone());
        }
        let response = req.send().await;
        match response {
            Err(e) => {
                let kind = if e.is_timeout() {
                    "request timed out"
                } else if e.is_connect() {
                    "connection failed"
                } else {
                    "request failed"
                };
                last_error = FetchFailure::Retry(format!("fetch wasm url: {kind}"));
            }
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    // Fast-reject an honest oversized Content-Length before
                    // opening the body stream; the streaming counter below still
                    // guards absent/false/chunked lengths.
                    if resp.content_length().is_some_and(|cl| cl > MAX_MODULE_BYTES as u64) {
                        return Err(FetchFailure::Stop(format!(
                            "fetch wasm url: body exceeds {MAX_MODULE_BYTES} bytes"
                        )));
                    }
                    let (body, truncated) = crate::util::http_body::stream_body_capped(resp, MAX_MODULE_BYTES)
                        .await
                        .map_err(|_| FetchFailure::Retry("read wasm body: response error".into()))?;
                    if truncated {
                        return Err(FetchFailure::Stop(format!(
                            "fetch wasm url: body exceeds {MAX_MODULE_BYTES} bytes"
                        )));
                    }
                    return Ok(body.to_vec());
                }
                let message = format!("fetch wasm url: status {status}");
                last_error = if status.is_server_error() {
                    FetchFailure::Retry(message)
                } else {
                    FetchFailure::Stop(message)
                };
                if status.is_client_error() {
                    // 4xx is definitive — do not retry.
                    return Err(last_error);
                }
            }
        }
        // Response streaming/error classification for this attempt is done;
        // release before any retry backoff or next permit competition.
        drop(permit);
    }
    Err(last_error)
}

/// A compiled module plus its instance pool. Cheaply shared (`Arc`) across
/// concurrent requests once loaded.
pub struct ModuleEntry {
    _artifact: Option<Arc<artifacts::Compiled>>,
    _metrics: WasmModuleMetrics,
    engine: Engine,
    instance_pre: InstancePre<HostState>,
    pool: Mutex<Vec<PooledVm>>,
    retired: AtomicBool,
    pool_metric: edgion_common::observe::metrics_facade::GaugeContribution,
    pool_cap: usize,
    vm_config: Vec<u8>,
    plugin_config: Vec<u8>,
    /// Human-readable source descriptor for metrics labels.
    pub(super) metrics_label: String,
    /// Module-wide shared KV, cloned into every pooled VM's HostState.
    /// Freed after the plugin and its last in-flight lease release this entry.
    shared_data: Arc<SharedData>,
    /// Per-hook budget for background (tick) leases; mirrors the config's
    /// `timeoutMs`.
    hook_timeout_ms: u64,
    /// Background `proxy_on_tick` driver, started once when a guest sets a
    /// nonzero tick period. Holds a `Weak` back-reference; aborted on Drop.
    tick_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Latest trusted guest-selected tick period.
    tick_period_ms: AtomicU64,
    /// Publication/lifecycle gate. Prepared entries and entries being stopped
    /// for refresh cannot spawn a replacement task from a concurrent acquire.
    tick_enabled: AtomicBool,
    tick_owner: Mutex<std::sync::Weak<artifacts::Deployment>>,
    /// Immutable authorization from the owning plugin configuration.
    tick_callouts: Arc<TickCalloutState>,
    /// Request-body callbacks require one complete bounded request body.
    has_request_body_hook: bool,
    /// A response-only binding has a selected callback or HTTP context lifecycle work.
    pub(super) needs_response_context: bool,
}

impl Drop for ModuleEntry {
    fn drop(&mut self) {
        if let Some(handle) = self.tick_task.lock().take() {
            handle.abort();
        }
    }
}

// Manual impl: `Store<HostState>` inside `PooledVm` isn't `Debug`, but
// callers (notably `Result::unwrap_err` in tests) need `Arc<ModuleEntry>` to
// satisfy `Debug` when it appears in the `Ok` side of a `Result`.
impl std::fmt::Debug for ModuleEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleEntry")
            .field("pool_cap", &self.pool_cap)
            .field("pool_len", &self.pool.lock().len())
            .finish_non_exhaustive()
    }
}

struct PooledVm {
    store: Store<HostState>,
    callbacks: super::callbacks::GuestCallbacks,
    next_ctx_id: i32,
    /// Released after the Store, including while retained in an idle pool.
    _guest_memory: Arc<super::admission::GuestMemory>,
    _instance_permit: tokio::sync::OwnedSemaphorePermit,
    // Must drop after Store; a retained VM owns both global idle limits.
    idle_reservation: Option<super::admission::IdleReservation>,
}

impl ModuleEntry {
    #[cfg(test)]
    pub fn pool_len(&self) -> usize {
        self.pool.lock().len()
    }

    /// Lease an initialized VM: pop a warm one from the pool or instantiate
    /// fresh from `InstancePre`. `timeout_ms` bounds the guest calls made
    /// through the returned lease (via epoch interruption).
    pub fn acquire(self: &Arc<Self>, timeout_ms: u64) -> Result<VmLease, String> {
        self.acquire_classified(timeout_ms).map_err(|e| e.to_string())
    }

    fn acquire_classified(self: &Arc<Self>, timeout_ms: u64) -> Result<VmLease, LoadError> {
        let vm = {
            let mut pool = self.pool.lock();
            let mut vm = pool.pop();
            if let Some(vm) = &mut vm {
                vm.idle_reservation.take();
            }
            if self.retired.load(Ordering::Acquire) {
                self.pool_metric.clear();
            } else {
                self.pool_metric.set(pool.len() as f64);
            }
            vm
        };
        let vm = match vm {
            Some(vm) => vm,
            None => {
                record_wasm_instance_instantiate(&self.metrics_label);
                let vm = self.new_vm(timeout_ms)?;
                // A guest typically requests its tick period during
                // on_vm_start/on_configure, which just ran inside new_vm.
                self.maybe_start_tick(vm.store.data().tick_period_ms);
                vm
            }
        };
        // The epoch deadline is armed per hook call (see `call_headers_hook`),
        // not here: `set_epoch_deadline` is relative to the current epoch,
        // and a POOLED instance can sit idle in `ModuleEntry::pool` for an
        // arbitrary amount of time between requests while the background
        // ticker keeps advancing the engine epoch, so a deadline armed once
        // here (at `acquire` time) would often already be stale by the time
        // this lease's hook call actually runs.
        Ok(VmLease {
            entry: self.clone(),
            vm: Some(vm),
            timeout_ms,
            healthy: true,
            open_context: None,
            return_to_pool: true,
        })
    }

    fn acquire_timer(self: &Arc<Self>) -> Result<VmLease, String> {
        Ok(VmLease {
            entry: self.clone(),
            vm: Some(self.new_vm(self.hook_timeout_ms).map_err(|e| e.to_string())?),
            timeout_ms: self.hook_timeout_ms,
            healthy: true,
            open_context: None,
            return_to_pool: false,
        })
    }

    /// Start the module tick task once a guest requested a nonzero period.
    /// Idempotent; requires a tokio runtime (skipped otherwise, e.g. in
    /// sync-only unit tests). The resident timer lease retains its loaded entry;
    /// the separate plugin owner explicitly aborts the task when shutting down.
    fn selected_for_tick(self: &Arc<Self>) -> bool {
        if self._artifact.is_none() {
            return true;
        }
        let owner = self.tick_owner.lock().upgrade();
        owner
            .and_then(|d| d.select())
            .is_some_and(|selected| Arc::ptr_eq(&selected, self))
    }

    fn activate_tick(self: &Arc<Self>, period_ms: u64) {
        self.tick_enabled.store(true, Ordering::Release);
        self.maybe_start_tick(period_ms);
    }

    fn maybe_start_tick(self: &Arc<Self>, period_ms: u64) {
        if !self.tick_enabled.load(Ordering::Acquire)
            || period_ms == 0
            || tokio::runtime::Handle::try_current().is_err()
        {
            return;
        }
        let mut guard = self.tick_task.lock();
        if !self.tick_enabled.load(Ordering::Acquire) || guard.is_some() {
            return;
        }
        self.tick_period_ms.store(period_ms, Ordering::Release);
        let weak = Arc::downgrade(self);
        let label = self.metrics_label.clone();
        #[cfg(test)]
        let test_tick_state = self.tick_callouts.clone();
        let handle = tokio::spawn(async move {
            #[cfg(test)]
            let _test_task = TestTickTaskGuard::new(test_tick_state);
            let mut period = period_ms.max(MIN_TICK_PERIOD_MS);
            let mut resident: Option<VmLease> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(period)).await;
                let Some(entry) = weak.upgrade() else { break };
                // Watcher notifications can lag a preference or visibility change.
                // Skip this round during handoff and keep the timer restartable.
                if !entry.selected_for_tick() {
                    continue;
                }
                let mut lease = match resident.take().map(Ok).unwrap_or_else(|| entry.acquire_timer()) {
                    Ok(l) => l,
                    Err(e) => {
                        tracing::warn!(error = %e, module = %label, "wasm tick: instance acquire failed");
                        continue;
                    }
                };
                lease.state_mut().begin_phase(
                    WasmPhase::Tick,
                    Vec::new(),
                    Vec::new(),
                    std::collections::HashMap::new(),
                );
                let grant = &entry.tick_callouts.grant;
                let armed = if grant.allowlist.is_empty() {
                    None
                } else {
                    lease
                        .state_mut()
                        .arm_dispatch(grant.allowlist.clone(), grant.timeout_ms);
                    Some(grant.timeout_ms)
                };
                match lease.call_on_tick() {
                    Err(e) => {
                        tracing::warn!(error = %e, module = %label, "wasm on_tick trapped");
                        // The failed guest may have partially mutated its
                        // HostState. Discard it without reading that state and
                        // retry at the last trusted period with a fresh VM.
                        drop(lease);
                        continue;
                    }
                    Ok(()) => {
                        // Deliver callouts the guest dispatched from on_tick.
                        // The root context receives the callbacks; it exists
                        // for the whole VM lifetime, so unlike the request
                        // path there is no context to open/close here.
                        if let Some(timeout_ms) = armed {
                            if !lease.state().frame.pending_callouts.is_empty() {
                                // Cancellation safety: eviction aborts this task
                                // at an await point inside callout resolution,
                                // which drops the lease with guest state mid-
                                // round (a taken pending queue, a callout
                                // response staged for delivery). Poison first so
                                // that drop discards the VM instead of pooling
                                // it; healthy state is restored only on a clean
                                // round. The root context needs no close hook,
                                // so `open_context` cannot cover this like it
                                // covers the request path.
                                lease.poison();
                                match resolve_callouts_on(&mut lease, ROOT_CONTEXT_ID, timeout_ms, &label, None).await {
                                    Ok(outcome) => {
                                        if outcome.leftover != 0 {
                                            drop(lease);
                                            continue;
                                        }
                                        // The round completed without a trap or
                                        // cancellation: the VM is reusable again.
                                        lease.healthy = true;
                                        tracing::debug!(
                                            delivered = outcome.delivered,
                                            leftover = outcome.leftover,
                                            module = %label,
                                            "wasm tick callouts resolved"
                                        );
                                    }
                                    Err(e) => {
                                        tracing::warn!(error = %e, module = %label, "wasm tick callout delivery failed");
                                        // Callback failure poisons the lease;
                                        // no guest-controlled state is trusted
                                        // after this point.
                                        drop(lease);
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
                // The guest may adjust (or stop) its own tick period.
                let next = lease.state().tick_period_ms;
                lease.state_mut().release_phase_payloads();
                resident = Some(lease);
                entry.tick_period_ms.store(next, Ordering::Release);
                if next == 0 {
                    entry.tick_enabled.store(false, Ordering::Release);
                    tracing::info!(module = %label, "wasm tick stopped by guest (period 0)");
                    break;
                }
                period = next.max(MIN_TICK_PERIOD_MS);
            }
        });
        *guard = Some(handle);
    }

    /// Retire publication without invalidating in-flight request leases.
    fn retire(&self) {
        // Serialize retirement with pool returns. Existing leases stay valid,
        // but their eventual return cannot retain retired guest heaps.
        let idle = {
            let mut pool = self.pool.lock();
            self.retired.store(true, Ordering::Release);
            self.pool_metric.clear();
            std::mem::take(&mut *pool)
        };
        drop(idle);
        self.stop_tick();
    }

    /// Stop future tick work without resetting healthy request guests.
    fn stop_tick(&self) {
        let handle = {
            let mut task = self.tick_task.lock();
            self.tick_enabled.store(false, Ordering::Release);
            task.take()
        };
        if let Some(handle) = handle {
            handle.abort();
        }
    }

    pub fn has_request_body_hook(&self) -> bool {
        self.has_request_body_hook
    }

    #[cfg(test)]
    pub fn shared_data_for_test(&self) -> &SharedData {
        &self.shared_data
    }

    fn new_vm(&self, timeout_ms: u64) -> Result<PooledVm, LoadError> {
        let instance_permit = instance_permits()
            .clone()
            .try_acquire_owned()
            .map_err(|_| LoadError::InstanceCapacity)?;
        let host = HostState::new(
            self.vm_config.clone(),
            self.plugin_config.clone(),
            self.metrics_label.clone(),
            self.shared_data.clone(),
        );
        // Declared before Store so failed initialization destroys Store first.
        let guest_memory = host.guest_memory.clone();
        let mut store = Store::new(&self.engine, host);
        store.set_epoch_deadline(timeout_ms / EPOCH_TICK_MS + 2);
        // Cap guest linear-memory/table growth (defense in depth). The pooling
        // allocator's default per-instance memory cap is effectively the full
        // wasm32 4 GiB; `HostState`'s `ResourceLimiter` impl keeps a guest — and
        // therefore each `read_guest` transient copy sized by its memory —
        // within `MAX_GUEST_MEMORY_BYTES`. Must be set before instantiation so
        // the initial memory allocation is also limited.
        store.limiter(|state| state as &mut dyn wasmtime::ResourceLimiter);
        let instance = (|| -> Result<_, String> {
            let instance = run_guest_boundary(|| {
                self.instance_pre
                    .instantiate(&mut store)
                    .map_err(|e| format!("instantiate: {e}"))
            })?;
            // Optional module initializers (WASI-style reactors/commands). Not
            // every guest exports one; absence is not an error.
            for init in ["_initialize", "_start"] {
                if let Ok(f) = instance.get_typed_func::<(), ()>(&mut store, init) {
                    run_guest_boundary(|| f.call(&mut store, ()).map_err(|e| format!("{init}: {e}")))?;
                    break;
                }
            }
            // proxy-wasm lifecycle: root context -> vm_start -> configure.
            if let Ok(f) = instance.get_typed_func::<(i32, i32), ()>(&mut store, "proxy_on_context_create") {
                run_guest_boundary(|| {
                    f.call(&mut store, (ROOT_CONTEXT_ID, 0))
                        .map_err(|e| format!("proxy_on_context_create(root): {e}"))
                })?;
            }
            if let Ok(f) = instance.get_typed_func::<(i32, i32), i32>(&mut store, "proxy_on_vm_start") {
                let ok = run_guest_boundary(|| {
                    f.call(&mut store, (ROOT_CONTEXT_ID, self.vm_config.len() as i32))
                        .map_err(|e| format!("proxy_on_vm_start: {e}"))
                })?;
                if ok == 0 {
                    return Err("proxy_on_vm_start returned false".to_string());
                }
            }
            if let Ok(f) = instance.get_typed_func::<(i32, i32), i32>(&mut store, "proxy_on_configure") {
                let ok = run_guest_boundary(|| {
                    f.call(&mut store, (ROOT_CONTEXT_ID, self.plugin_config.len() as i32))
                        .map_err(|e| format!("proxy_on_configure: {e}"))
                })?;
                if ok == 0 {
                    return Err("proxy_on_configure returned false".to_string());
                }
            }
            Ok(instance)
        })()
        .map_err(|error| {
            if self._artifact.is_some() && guest_memory.contended() {
                LoadError::InstanceCapacity
            } else {
                LoadError::Module(error)
            }
        })?;
        let callbacks = super::callbacks::GuestCallbacks::resolve(instance, &mut store);
        Ok(PooledVm {
            _instance_permit: instance_permit,
            idle_reservation: None,
            _guest_memory: guest_memory,
            store,
            callbacks,
            next_ctx_id: ROOT_CONTEXT_ID + 1,
        })
    }
}

fn decode_guest_config(
    field_name: &str,
    raw: Option<&edgion_resources::plugin_configs::WasmRawConfig>,
) -> Result<Vec<u8>, String> {
    raw.map_or_else(
        || Ok(Vec::new()),
        |value| value.guest_bytes().map_err(|error| format!("{field_name} {error}")),
    )
}

/// A leased VM, borrowed from a `ModuleEntry` pool. Returns to the pool on
/// drop unless poisoned (a trap or protocol violation during the lease).
pub struct VmLease {
    entry: Arc<ModuleEntry>,
    vm: Option<PooledVm>,
    /// Per-hook wall-clock budget, re-armed at the start of every hook call
    /// (see `call_headers_hook`) since the pooled instance backing this
    /// lease may have sat idle in `ModuleEntry::pool` for an arbitrary
    /// amount of time before being acquired, which would leave a deadline
    /// armed once at `acquire` time already stale relative to the
    /// continuously-advancing engine epoch.
    timeout_ms: u64,
    healthy: bool,
    /// Request context intentionally kept alive across async callout
    /// resolution. If the owning future is cancelled before `close_context`,
    /// the VM must be discarded rather than pooled with abandoned guest
    /// state. Drop never calls guest lifecycle hooks.
    open_context: Option<i32>,
    return_to_pool: bool,
}

impl VmLease {
    /// Open one HTTP context for an entire request binding. Header EOS is
    /// supplied by the transport/body driver, not assumed from the hook type.
    pub fn open_request(&mut self, num_headers: i32, eos: bool) -> Result<i32, String> {
        if self.open_context.is_some() || !self.healthy {
            self.poison();
            return Err("wasm request context unavailable".into());
        }
        let (id, action) =
            self.open_and_call_with("proxy_on_request_headers", "request_headers", num_headers, eos as i32)?;
        self.open_context = Some(id);
        Ok(action)
    }

    /// Open a response-only stream without dispatching any request callbacks.
    pub(super) fn open_response_context(&mut self) -> Result<(), String> {
        if self.open_context.is_some() || !self.healthy {
            self.poison();
            return Err("wasm response context unavailable".into());
        }
        let id = self.next_context_id();
        let timeout_ms = self.timeout_ms;
        let vm = self.vm_mut();
        vm.store.set_epoch_deadline(timeout_ms / EPOCH_TICK_MS + 2);
        if let Err(error) = Self::create_http_context(vm, id) {
            self.poison();
            return Err(error);
        }
        self.open_context = Some(id);
        Ok(())
    }

    fn create_http_context(vm: &mut PooledVm, ctx_id: i32) -> Result<(), String> {
        if let Some(f) = vm.callbacks.create.as_ref() {
            run_guest_boundary(|| {
                f.call(&mut vm.store, (ctx_id, ROOT_CONTEXT_ID))
                    .map_err(|e| format!("proxy_on_context_create: {e}"))
            })?;
        }
        Ok(())
    }

    pub fn context_id(&self) -> Option<i32> {
        self.open_context
    }

    /// Invoke a later event on the existing guest object without create/delete.
    pub fn call_bound(&mut self, hook: &'static str, size: i32, eos: bool) -> Result<i32, String> {
        let id = self
            .open_context
            .filter(|_| self.healthy)
            .ok_or_else(|| "wasm request context unavailable".to_string())?;
        // Preserve header/request-body hook metrics. Streaming observation uses
        // only its once-per-request diagnostic, never new per-chunk telemetry.
        let phase = match hook {
            "proxy_on_request_body" => Some("request_body"),
            "proxy_on_response_headers" => Some("response_headers"),
            _ => None,
        };
        let started = phase.map(|_| Instant::now());
        let timeout = if hook == "proxy_on_response_body" {
            response_body_timeout_ms(self.timeout_ms)
        } else {
            self.timeout_ms
        };
        let result = (|| {
            let vm = self.vm_mut();
            vm.store.set_epoch_deadline(timeout / EPOCH_TICK_MS + 2);
            let Some(f) = vm.callbacks.http(hook) else {
                return Ok(0);
            };
            run_guest_boundary(|| {
                f.call(&mut vm.store, (id, size, eos as i32))
                    .map_err(|_| "wasm bound hook trapped".into())
            })
        })();
        if let (Some(phase), Some(started)) = (phase, started) {
            record_wasm_hook_duration(
                &self.entry.metrics_label,
                phase,
                started.elapsed().as_secs_f64() * 1000.0,
            );
            if result.is_err() {
                record_wasm_trap(&self.entry.metrics_label, phase);
            }
        }
        if result.is_err() {
            self.poison();
        }
        result
    }

    pub fn call_bound_trailers(&mut self, count: i32) -> Result<i32, String> {
        let id = self
            .open_context
            .filter(|_| self.healthy)
            .ok_or_else(|| "wasm request context unavailable".to_string())?;
        let timeout = self.timeout_ms;
        let result = (|| {
            let vm = self.vm_mut();
            vm.store.set_epoch_deadline(timeout / EPOCH_TICK_MS + 2);
            let Some(f) = vm.callbacks.response_trailers.as_ref() else {
                return Ok(0);
            };
            run_guest_boundary(|| {
                f.call(&mut vm.store, (id, count))
                    .map_err(|_| "wasm trailer hook trapped".into())
            })
        })();
        if result.is_err() {
            self.poison();
        }
        result
    }

    /// Mark this lease unhealthy so `Drop` discards the VM instead of
    /// returning it to the pool. Public so callers (the Task-5 plugin) can
    /// poison on their own detected failure modes too.
    pub(crate) fn is_healthy(&self) -> bool {
        self.healthy
    }

    pub fn poison(&mut self) {
        self.healthy = false;
    }

    fn vm_mut(&mut self) -> &mut PooledVm {
        self.vm.as_mut().expect("lease taken")
    }

    /// Allocate a fresh per-request context id (never reuses `ROOT_CONTEXT_ID`).
    pub fn next_context_id(&mut self) -> i32 {
        let vm = self.vm_mut();
        vm.next_ctx_id = vm.next_ctx_id.wrapping_add(1).max(2);
        vm.next_ctx_id
    }

    /// Run the full request-headers hook sequence for a fresh context and
    /// close it immediately. Any trap poisons the lease. Returns the guest
    /// Action (0=Continue). Used when the caller does not need the context
    /// to outlive the hook (no callout support on this path).
    pub fn call_on_request_headers(&mut self, num_headers: i32) -> Result<i32, String> {
        let (ctx_id, action) = self.open_and_call("proxy_on_request_headers", "request_headers", num_headers)?;
        self.close_context(ctx_id)?;
        Ok(action)
    }

    /// Drive `proxy_on_request_body` once in buffer mode. The full request
    /// body must already be staged in `HostState::request_body` (exposed to
    /// the guest via `get_buffer_bytes(HttpRequestBody)`). A guest without
    /// the hook is a no-op (`Ok(0)`), checked before any context is opened.
    pub fn call_on_request_body(&mut self, body_size: i32, end_of_stream: bool) -> Result<i32, String> {
        {
            let vm = self.vm.as_mut().expect("lease taken");
            if vm.callbacks.http("proxy_on_request_body").is_none() {
                return Ok(0);
            }
        }
        let (ctx_id, action) =
            self.open_and_call_with("proxy_on_request_body", "request_body", body_size, end_of_stream as i32)?;
        self.close_context(ctx_id)?;
        Ok(action)
    }

    /// Open a fresh context and run the request-headers hook WITHOUT closing
    /// the context, so a paused guest can later receive
    /// `proxy_on_http_call_response` on it. The caller must eventually call
    /// `close_context` (any outcome, including local response).
    pub fn call_on_request_headers_open(&mut self, num_headers: i32) -> Result<(i32, i32), String> {
        if self.open_context.is_some() {
            self.poison();
            return Err("request context already open on this lease".to_string());
        }
        let result = self.open_and_call("proxy_on_request_headers", "request_headers", num_headers);
        if let Ok((ctx_id, _)) = &result {
            self.open_context = Some(*ctx_id);
        }
        result
    }

    /// Deliver one callout result to the paused guest. The response payload
    /// must already be staged in `HostState::callout_response`; proxy-wasm
    /// signals failure as `num_headers == 0`.
    pub fn call_on_http_call_response(
        &mut self,
        ctx_id: i32,
        token: u32,
        num_headers: i32,
        body_size: i32,
    ) -> Result<(), String> {
        let hook_start = Instant::now();
        let timeout_ms = self.timeout_ms;
        let result = (|| -> Result<(), String> {
            let vm = self.vm.as_mut().expect("lease taken");
            vm.store.set_epoch_deadline(timeout_ms / EPOCH_TICK_MS + 2);
            // SDKs route by token internally; the context id parameter names
            // the dispatching context.
            let f = vm
                .callbacks
                .callout
                .as_ref()
                .ok_or_else(|| "guest missing proxy_on_http_call_response".to_string())?;
            run_guest_boundary(|| {
                f.call(&mut vm.store, (ctx_id, token as i32, num_headers, body_size, 0))
                    .map_err(|e| format!("proxy_on_http_call_response trapped: {e}"))
            })?;
            Ok(())
        })();
        record_wasm_hook_duration(
            &self.entry.metrics_label,
            "http_call_response",
            Instant::now().saturating_duration_since(hook_start).as_secs_f64() * 1000.0,
        );
        if result.is_err() {
            record_wasm_trap(&self.entry.metrics_label, "http_call_response");
            self.poison();
        }
        result
    }

    /// Invoke `proxy_on_tick(ROOT_CONTEXT_ID)`. A guest without the export
    /// is a no-op (it may have set a tick period through a shared SDK path
    /// without implementing the callback).
    pub fn call_on_tick(&mut self) -> Result<(), String> {
        let hook_start = Instant::now();
        let timeout_ms = self.timeout_ms;
        let result = (|| -> Result<(), String> {
            let vm = self.vm.as_mut().expect("lease taken");
            vm.store.set_epoch_deadline(timeout_ms / EPOCH_TICK_MS + 2);
            let Some(f) = vm.callbacks.tick.as_ref() else {
                return Ok(());
            };
            run_guest_boundary(|| {
                f.call(&mut vm.store, ROOT_CONTEXT_ID)
                    .map_err(|e| format!("proxy_on_tick trapped: {e}"))
            })
        })();
        record_wasm_hook_duration(
            &self.entry.metrics_label,
            "tick",
            Instant::now().saturating_duration_since(hook_start).as_secs_f64() * 1000.0,
        );
        if result.is_err() {
            record_wasm_trap(&self.entry.metrics_label, "tick");
            self.poison();
        }
        result
    }

    /// Close a context opened by `call_on_request_headers_open`
    /// (`proxy_on_done` + `proxy_on_delete`). Failures poison the lease.
    pub fn close_context(&mut self, ctx_id: i32) -> Result<(), String> {
        if !self.healthy {
            return Err("wasm context is poisoned".into());
        }
        let timeout_ms = self.timeout_ms;
        let result = (|| -> Result<(), String> {
            let vm = self.vm.as_mut().expect("lease taken");
            vm.store.set_epoch_deadline(timeout_ms / EPOCH_TICK_MS + 2);
            if let Some(f) = vm.callbacks.done.as_ref() {
                let done =
                    run_guest_boundary(|| f.call(&mut vm.store, ctx_id).map_err(|e| format!("proxy_on_done: {e}")))?;
                if done == 0 {
                    return Err("wasm deferred completion is unsupported".into());
                }
            }
            if let Some(f) = vm.callbacks.delete.as_ref() {
                run_guest_boundary(|| {
                    f.call(&mut vm.store, ctx_id)
                        .map_err(|e| format!("proxy_on_delete: {e}"))
                })?;
            }
            Ok(())
        })();
        if result.is_err() {
            record_wasm_trap(&self.entry.metrics_label, "context_close");
            self.poison();
        } else if self.open_context == Some(ctx_id) {
            self.open_context = None;
        }
        result
    }

    fn open_and_call(&mut self, hook: &str, phase_label: &'static str, num_headers: i32) -> Result<(i32, i32), String> {
        self.open_and_call_with(hook, phase_label, num_headers, 1)
    }

    /// Open a fresh context and invoke `hook(ctx_id, arg2, arg3)`. Header
    /// hooks pass (num_headers, end_of_stream=1); the body hook passes
    /// (body_size, end_of_stream).
    fn open_and_call_with(
        &mut self,
        hook: &str,
        phase_label: &'static str,
        arg2: i32,
        arg3: i32,
    ) -> Result<(i32, i32), String> {
        let hook_start = Instant::now();
        let ctx_id = self.next_context_id();
        let timeout_ms = self.timeout_ms;
        let result = (|| -> Result<i32, String> {
            let vm = self.vm.as_mut().expect("lease taken");
            // Re-arm relative to the CURRENT epoch: the engine epoch advances
            // continuously via the background ticker even while this
            // instance sits idle in the pool, so a deadline armed once at
            // `acquire` time would often already be stale by the time this
            // hook call actually runs. `+2` ticks of slack so a call right
            // before a tick boundary still gets ~timeout_ms.
            vm.store.set_epoch_deadline(timeout_ms / EPOCH_TICK_MS + 2);
            Self::create_http_context(vm, ctx_id)?;
            let f = vm.callbacks.http(hook).ok_or_else(|| format!("guest missing {hook}"))?;
            let action = run_guest_boundary(|| {
                f.call(&mut vm.store, (ctx_id, arg2, arg3))
                    .map_err(|e| format!("{hook} trapped: {e}"))
            })?;
            Ok(action)
        })();
        record_wasm_hook_duration(
            &self.entry.metrics_label,
            phase_label,
            Instant::now().saturating_duration_since(hook_start).as_secs_f64() * 1000.0,
        );
        match result {
            Ok(action) => Ok((ctx_id, action)),
            Err(e) => {
                record_wasm_trap(&self.entry.metrics_label, phase_label);
                self.poison();
                Err(e)
            }
        }
    }

    /// Access host state for snapshot fill / result drain.
    pub fn state_mut(&mut self) -> &mut HostState {
        self.vm_mut().store.data_mut()
    }

    pub fn state(&self) -> &HostState {
        self.vm.as_ref().expect("lease taken").store.data()
    }
}

impl Drop for VmLease {
    fn drop(&mut self) {
        if let Some(mut vm) = self.vm.take() {
            if self.return_to_pool && self.healthy && self.open_context.is_none() {
                vm.store.data_mut().release_phase_payloads();
                {
                    let mut pool = self.entry.pool.lock();
                    let retired = self.entry.retired.load(Ordering::Acquire);
                    if !retired && pool.len() < self.entry.pool_cap {
                        vm.idle_reservation = super::admission::try_idle(vm._guest_memory.bytes());
                        if vm.idle_reservation.is_some() {
                            pool.push(vm);
                            self.entry.pool_metric.set(pool.len() as f64);
                            return;
                        }
                    }
                    if retired {
                        self.entry.pool_metric.clear();
                    } else {
                        self.entry.pool_metric.set(pool.len() as f64);
                    }
                }
                drop(vm);
                record_wasm_instance_discard(&self.entry.metrics_label, "over_capacity");
            } else {
                // A trapped lease and a healthy lease abandoned with an open
                // request context are both unsafe to reuse. Drop the Store
                // without invoking guest code or returning it to the pool.
                if !self.healthy || self.open_context.is_some() {
                    record_wasm_instance_discard(&self.entry.metrics_label, "poisoned");
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/wasm/vm_manager_test.rs"]
pub(crate) mod tests;

fn compile_bytes(
    compile_engine: &Engine,
    bytes: &[u8],
    expected_sha256: Option<String>,
) -> Result<(Module, edgion_wasm::CompatibilityReport, Duration), String> {
    if let Some(expected) = expected_sha256 {
        let actual = hex::encode(Sha256::digest(bytes));
        if !actual.eq_ignore_ascii_case(&expected) {
            return Err(format!("sha256 mismatch: expected {expected}, got {actual}"));
        }
    }
    let compatibility = edgion_wasm::analyze(bytes);
    if !compatibility.compatible {
        return Err("wasm compatibility check failed".to_string());
    }
    let compile_start = Instant::now();
    let module = Module::new(compile_engine, bytes).map_err(|_| "wasm compile failed".to_string())?;
    Ok((
        module,
        compatibility,
        Instant::now().saturating_duration_since(compile_start),
    ))
}
struct GuestInput {
    engine: Engine,
    module: Module,
    compatibility: edgion_wasm::CompatibilityReport,
    label: String,
    artifact: Option<Arc<artifacts::Compiled>>,
}
fn initialize_guest(
    input: GuestInput,
    config: &WasmConfig,
    tick_callouts: Arc<TickCalloutState>,
    oci_meta: Option<OciLoadedMeta>,
    add_host_abi: impl FnOnce(&mut Linker<HostState>) -> Result<(), String>,
) -> Result<PreparedModule, LoadError> {
    let GuestInput {
        engine,
        module,
        compatibility,
        label,
        artifact,
    } = input;
    let vm_config = decode_guest_config("vmConfig", config.vm_config.as_ref())?;
    let plugin_config = decode_guest_config("pluginConfig", config.plugin_config.as_ref())?;
    let has_request_body_hook = compatibility
        .hooks
        .iter()
        .any(|hook| hook.name == "proxy_on_request_body");
    let needs_response_context = compatibility.hooks.iter().any(|hook| match hook.name.as_str() {
        "proxy_on_context_create" | "proxy_on_done" | "proxy_on_delete" => true,
        "proxy_on_response_headers" => config.response.headers,
        "proxy_on_response_body" => config.response.body,
        "proxy_on_response_trailers" => config.response.trailers,
        _ => false,
    });
    let mut linker: Linker<HostState> = Linker::new(&engine);
    add_host_abi(&mut linker)?;
    // Defense in depth after the compatibility profile rejects unknown
    // imports. Must run after add_to_linker so real host functions win.
    linker
        .define_unknown_imports_as_traps(&module)
        .map_err(|e| format!("linker traps: {e}"))?;
    let instance_pre = linker
        .instantiate_pre(&module)
        .map_err(|e| format!("instantiate_pre: {e}"))?;
    let entry = Arc::new(ModuleEntry {
        _artifact: artifact,
        _metrics: wasm_module_metrics(&label),
        engine,
        instance_pre,
        pool: Mutex::new(Vec::new()),
        retired: AtomicBool::new(false),
        pool_metric: wasm_pool_size_contribution(&label),
        pool_cap: config.instance_pool_size,
        vm_config,
        plugin_config,
        shared_data: Arc::new(SharedData::new(label.clone())),
        metrics_label: label,
        hook_timeout_ms: config.timeout_ms,
        tick_task: Mutex::new(None),
        tick_period_ms: AtomicU64::new(0),
        tick_enabled: AtomicBool::new(false),
        tick_owner: Mutex::new(std::sync::Weak::new()),
        tick_callouts,
        has_request_body_hook,
        needs_response_context,
    });
    // Warm one instance to validate guest init. Ticks stay disabled until
    // publication activates the period observed during initialization.
    let warm = entry
        .acquire_classified(entry.hook_timeout_ms)
        .map_err(|error| match error {
            LoadError::Module(error) => LoadError::Module(format!("wasm instance init failed: {error}")),
            capacity => capacity,
        })?;
    let tick_period_ms = warm.state().tick_period_ms;
    drop(warm);
    Ok(PreparedModule {
        entry,
        oci: oci_meta,
        tick_period_ms,
    })
}
