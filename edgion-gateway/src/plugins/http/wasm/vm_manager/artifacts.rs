//! Process-local artifact and guest lifetimes. Only cold publication and
//! preparation write these cells. Requests only borrow a snapshot and load Arcs.
use super::super::{admission, oci};
use super::*;
use crate::observe::metrics::registry::wasm_refresh_failures;
use crate::plugins::runtime::edgion_config_data::{
    capture_global_edgion_config_data_snapshot as snapshot, EdgionConfigDataSnapshot,
};
use edgion_common::link_sys_core::{fingerprint::*, outbound_tls::*};
use edgion_resources::plugin_configs::{OciImageRef, OciPullPolicy};
use edgion_resources::{
    refs::{artifact::ArtifactFields, outbound_tls::BoundLocalTlsSelection},
    resources::{
        edgion_config_data::{ConfigDataVisibility, ConfigEntry, WasmArtifact},
        edgion_plugins::ip_reference_set::IpReadScope,
    },
    EdgionConfigData,
};
use std::sync::LazyLock;
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) enum State {
    Disabled,
    Invalid,
    Missing,
    Forbidden,
    Preparing,
    Capacity,
    FetchFailed,
    DigestMismatch,
    CompileFailed,
    GuestInitFailed,
    Ready,
}

// Only the worker holds a subscription. Notifications coalesce into one
// permit per deployment, including while an artifact is still missing.
type Subscribers = std::collections::HashMap<String, Vec<Arc<Notify>>>;
static CHANGES: LazyLock<Mutex<Subscribers>> = LazyLock::new(Default::default);
struct Subscription {
    keys: Vec<String>,
    wake: Arc<Notify>,
}
impl Subscription {
    fn new(candidates: &[Candidate]) -> Self {
        let wake = Arc::new(Notify::new());
        let keys: Vec<_> = candidates.iter().map(|c| c.key.clone()).collect();
        let mut changes = CHANGES.lock();
        for key in &keys {
            changes.entry(key.clone()).or_default().push(wake.clone());
        }
        Self { keys, wake }
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        let mut changes = CHANGES.lock();
        for key in &self.keys {
            if let Some(entries) = changes.get_mut(key) {
                entries.retain(|v| !Arc::ptr_eq(v, &self.wake));
                if entries.is_empty() {
                    changes.remove(key);
                }
            }
        }
    }
}
pub(crate) fn notify(key: &str) {
    if let Some(list) = CHANGES.lock().get(key) {
        for wake in list {
            wake.notify_one();
        }
    }
}
pub(in crate::plugins::http::wasm) fn subscription_count() -> usize {
    CHANGES.lock().values().map(Vec::len).sum()
}

pub(super) struct Compiled {
    pub(super) module: Module,
    pub(super) report: edgion_wasm::CompatibilityReport,
    pub(super) label: String,
    manifest_digest: Option<String>,
    _permit: OwnedSemaphorePermit,
}

/// Rotation may replace a worker while keeping its verified generation.
/// The token is never reconstructed from a digest or a resource name.
#[derive(Default)]
struct Generation {
    // Frequent registry Secret rotations must not postpone tag checks forever.
    next_poll: Mutex<Option<tokio::time::Instant>>,
}

pub(crate) struct Slot {
    fingerprint: Mutex<[u8; 32]>,
    content: [u8; 32],
    generation: Arc<Generation>,
    task: PluginTaskOwner<1>,
    started: AtomicBool,
    compiled: ArcSwapOption<Compiled>,
    // The artifact owns refresh diagnostics independently of serving readiness.
    refresh_failures: AtomicU64,
    refresh_failed: AtomicBool,
    state: Mutex<State>,
    tls_defaults: Mutex<Option<Arc<GlobalOutboundTlsSnapshot>>>,
    cache_owner: AtomicBool,
}

impl Slot {
    pub(crate) fn reconcile(raw: &EdgionConfigData, previous: Option<&Arc<Self>>) -> Option<Arc<Self>> {
        let ConfigEntry::WasmArtifact(a) = &raw.spec.data else {
            return None;
        };
        if !raw.spec.enable || !raw.validate_pre_parse().is_empty() {
            return None;
        }
        Self::with_defaults(raw, a, previous, outbound_global_default())
    }

    fn with_defaults(
        raw: &EdgionConfigData,
        a: &WasmArtifact,
        previous: Option<&Arc<Self>>,
        defaults: Arc<GlobalOutboundTlsSnapshot>,
    ) -> Option<Arc<Self>> {
        let source = &a.source;
        let mut content = FingerprintHasher::new();
        content.opt_str(raw.metadata.uid.as_deref());
        content.opt_str(a.sha256.as_deref().map(str::to_ascii_lowercase).as_deref());
        content.opt_str(source.file.as_deref());
        content.opt_str(source.inline.as_deref());
        let mut attempt = FingerprintHasher::new();
        let http = source.url.is_some() || source.url_secret_ref.is_some();
        if source.url_secret_ref.is_none() && source.resolved_url.is_some() {
            return None;
        }
        if http {
            let mut url = a.effective_url().ok()?;
            super::super::admit_configured_destination(&url).ok()?;
            attempt.bytes(url.as_str().as_bytes());
            url.set_query(None);
            content.bytes(url.as_str().as_bytes());
            content.bytes(&serde_json::to_vec(&source.url_secret_ref).ok()?);

            let fetch = source.fetch.as_ref();
            let auth = fetch.and_then(|f| f.auth_header_secret_ref.as_ref());
            let header = fetch.and_then(|f| f.resolved_auth_header.as_deref());
            if auth.is_some() != header.is_some()
                || header.is_some_and(|v| v.trim().is_empty() || reqwest::header::HeaderValue::from_str(v).is_err())
            {
                return None;
            }
            content.bytes(&serde_json::to_vec(&auth).ok()?);
            attempt.opt_str(header);
            if let Some(f) = fetch {
                attempt.u64(f.timeout_ms);
                attempt.bytes(&serde_json::to_vec(&f.retry).ok()?);
            }
            let tls = fetch.and_then(|f| f.tls.as_ref());
            hash_tls_policy(&mut content, tls);
            let local = tls.filter(|t| t.enabled).map(|t| &t.outbound);
            if let Some(local) = local {
                // Pin inherited policy axes independently from renewable PEM.
                if local.verify.is_none() {
                    content.opt_bool(Some(defaults.verify()));
                }
                if local.validation.is_none() {
                    content.bytes(&serde_json::to_vec(&defaults.validation()).ok()?);
                }
                if local.client_certificate_ref.is_none() {
                    content.bytes(&serde_json::to_vec(&defaults.client_reference()).ok()?);
                }
            }
            hash_tls_material(&mut attempt, tls);
            hash_tls_inheritance(&mut attempt, local, &defaults);
        }
        if let Some(spec) = &source.oci {
            oci::validate_credentials(spec).ok()?;
            content.bytes(&serde_json::to_vec(&(&spec.image, spec.pull_policy, &spec.pull_secret_ref)).ok()?);
            attempt.opt_str(spec.resolved_pull_secret.as_deref());
        }

        let content = content.finish();
        let previous = previous.filter(|old| old.content == content);
        let fingerprint = attempt.finish();
        if http {
            let fields = ArtifactFields::new(raw)?;
            let proof = validate_local_tls_selection(BoundLocalTlsSelection::artifact(&fields)).ok()?;
            validate_active_tls_inheritance(&proof, &defaults).ok()?;
            if let Some(old) = previous {
                if *old.fingerprint.lock() == fingerprint {
                    return Some(old.clone());
                }
                if old.compiled.load().is_some() {
                    // A ready HTTP slot has no worker left. Check renewed
                    // credentials with the actual TLS builder before reuse.
                    prepare_url_client(source.fetch.as_ref(), &proof, &defaults).ok()?;
                    *old.fingerprint.lock() = fingerprint;
                    return Some(old.clone());
                }
            }
        } else if let Some(old) = previous.filter(|old| *old.fingerprint.lock() == fingerprint) {
            return Some(old.clone());
        }

        let compiled = previous.filter(|_| source.oci.is_some()).and_then(|old| {
            // Close the publication gate before sampling the manifest. A
            // finishing poll can no longer advance the outgoing slot after
            // its replacement has copied an older compiled generation.
            old.task.close();
            old.compiled.load_full()
        });
        let state = if compiled.is_some() {
            State::Ready
        } else {
            State::Preparing
        };
        let generation = previous
            .filter(|_| compiled.is_some())
            .map(|old| old.generation.clone())
            .unwrap_or_default();
        if source.oci.is_some() {
            oci::cache::register_owner();
        }
        Some(Arc::new(Self {
            fingerprint: Mutex::new(fingerprint),
            content,
            generation,
            task: PluginTaskOwner::new(),
            started: AtomicBool::new(false),
            compiled: ArcSwapOption::from(compiled),
            refresh_failures: AtomicU64::new(0),
            refresh_failed: AtomicBool::new(false),
            state: Mutex::new(state),
            tls_defaults: Mutex::new(http.then_some(defaults)),
            cache_owner: AtomicBool::new(source.oci.is_some()),
        }))
    }

    pub(crate) fn refresh_failed(&self) -> bool {
        self.refresh_failed.load(Ordering::Acquire)
    }

    pub(crate) fn refresh_failures(&self) -> u64 {
        self.refresh_failures.load(Ordering::Relaxed)
    }

    // Only the active poller may publish an outcome, including after cancellation races.
    fn record_refresh_failure(&self) {
        self.refresh_failures.fetch_add(1, Ordering::Relaxed);
        self.refresh_failed.store(true, Ordering::Release);
        wasm_refresh_failures().increment(1);
    }

    pub(crate) fn cancel(&self) {
        self.task.close();
        if self.cache_owner.swap(false, Ordering::AcqRel) {
            oci::cache::unregister_owner();
        }
        // Old IP snapshots may outlive this slot. Active guests hold their own Arc.
        self.compiled.store(None);
    }

    pub(crate) fn start(self: &Arc<Self>, key: &str, raw: Arc<EdgionConfigData>) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let key = key.to_owned();
        let generation = self.generation.clone();
        let gate = self.task.handle();
        let defaults = self.tls_defaults.lock().clone();
        let mut manifest = self.compiled.load().as_ref().and_then(|m| m.manifest_digest.clone());
        let mut rejected = None;
        if self.task.handle().spawn(0, async move {
            let ConfigEntry::WasmArtifact(a) = &raw.spec.data else {
                return;
            };
            let polling = a.source.oci.as_ref().filter(|spec| {
                OciImageRef::parse(&spec.image)
                    .is_ok_and(|image| spec.effective_pull_policy(&image) == OciPullPolicy::Always)
            });
            let label = a.source.metrics_label();
            if polling.is_some() {
                wasm_refresh_failures().increment(0);
            }
            loop {
                if manifest.is_some() || rejected.is_some() {
                    let Some(spec) = polling else { return };
                    let deadline = *generation.next_poll.lock().get_or_insert_with(|| {
                        tokio::time::Instant::now() + Duration::from_secs(OCI_ALWAYS_RECHECK_SECS)
                    });
                    tokio::time::sleep_until(deadline).await;
                    let resolved = oci::resolve_manifest_digest(spec).await;
                    let Some(slot) = weak.upgrade() else { return };
                    let Some(replace) = gate.with_active(|| {
                        *generation.next_poll.lock() = None;
                        match resolved {
                            Err(_) => {
                                slot.record_refresh_failure();
                                false
                            }
                            Ok(digest) if Some(&digest) == manifest.as_ref() => {
                                slot.refresh_failed.store(false, Ordering::Release);
                                false
                            }
                            // A tag can roll back to the serving image and then point
                            // at the same rejected image again. No new preparation.
                            Ok(digest) if Some(&digest) == rejected.as_ref() => {
                                slot.refresh_failed.store(manifest.is_some(), Ordering::Release);
                                false
                            }
                            Ok(_) => true,
                        }
                    }) else {
                        return;
                    };
                    if !replace {
                        continue;
                    }
                }
                let result = prepare(&raw, defaults.as_deref(), &label).await;
                let retry = matches!(result, Err((_, Retry::AfterDelay)));
                let Some(slot) = weak.upgrade() else { return };
                if gate
                    .with_active(|| {
                        record_wasm_module_load(&label, if result.is_ok() { "ok" } else { "error" });
                        match result {
                            Ok(module) => {
                                slot.refresh_failed.store(false, Ordering::Release);
                                if manifest.is_some() && manifest == module.manifest_digest {
                                    return;
                                }
                                rejected = None;
                                manifest.clone_from(&module.manifest_digest);
                                let mut state = slot.state.lock();
                                slot.compiled.store(Some(Arc::new(module)));
                                *state = State::Ready;
                            }
                            Err((state, policy)) => {
                                if manifest.is_some() || rejected.is_some() {
                                    slot.record_refresh_failure();
                                }
                                // A mutable tag can recover from an invalid first image.
                                // Poll the manifest without recompiling identical bad bytes.
                                if let Retry::OnManifestChange(digest) = policy {
                                    rejected = Some(digest);
                                }
                                if manifest.is_some() {
                                    return;
                                }
                                *slot.state.lock() = state;
                            }
                        }
                        notify(&key);
                    })
                    .is_none()
                {
                    return;
                }
                drop(slot);
                if manifest.is_none() && rejected.is_none() {
                    if !retry {
                        return;
                    }
                    tokio::time::sleep(Duration::from_secs(LOAD_RETRY_SECS)).await;
                }
            }
        }) {
            self.tls_defaults.lock().take();
        } else {
            self.started.store(false, Ordering::Release);
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.cancel();
    }
}

enum Retry {
    Never,
    AfterDelay,
    OnManifestChange(String),
}

async fn prepare(
    raw: &EdgionConfigData,
    defaults: Option<&GlobalOutboundTlsSnapshot>,
    label: &str,
) -> Result<Compiled, (State, Retry)> {
    let invalid = || (State::Invalid, Retry::Never);
    let capacity = || (State::Capacity, Retry::AfterDelay);
    let failed = || (State::FetchFailed, Retry::AfterDelay);
    let ConfigEntry::WasmArtifact(a) = &raw.spec.data else {
        return Err(invalid());
    };
    let source = &a.source;
    let permit = admission::artifact_permits()
        .try_acquire_owned()
        .map_err(|_| capacity())?;
    // The HTTP pool bounds network waits separately so long retry backoffs
    // cannot starve guest initialization.
    let url_bytes = if let Some(defaults) = defaults {
        let client = {
            let fields = ArtifactFields::new(raw).ok_or_else(invalid)?;
            let proof =
                validate_local_tls_selection(BoundLocalTlsSelection::artifact(&fields)).map_err(|_| invalid())?;
            prepare_url_client(source.fetch.as_ref(), &proof, defaults).map_err(|_| invalid())?
        };
        let url = a.effective_url().map_err(|_| invalid())?;
        Some(
            fetch_url_round(url_fetch_permits(), url.as_str(), source.fetch.as_ref(), &client)
                .await
                .map_err(|failure| {
                    (
                        State::FetchFailed,
                        if matches!(failure, FetchFailure::Retry(_)) {
                            Retry::AfterDelay
                        } else {
                            Retry::Never
                        },
                    )
                })?,
        )
    } else {
        None
    };
    let prep = admission::wait_to_prepare().await.map_err(|_| capacity())?;
    let (bytes, manifest_digest, pipeline) = if let Some(spec) = &source.oci {
        let fetched = oci::fetch_oci_bytes(spec, prep.clone()).await.map_err(|_| failed())?;
        (fetched.bytes, Some(fetched.manifest_digest), Some(fetched.pipeline))
    } else {
        let bytes = if let Some(path) = &source.file {
            read_file_bounded(path).await.map_err(|_| failed())?
        } else if let Some(inline) = &source.inline {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(inline)
                .map_err(|_| invalid())?
        } else {
            url_bytes.ok_or_else(invalid)?
        };
        (oci::cache::ArtifactBytes::from(bytes), None, None)
    };
    let engine = global_vm_manager()
        .engine
        .clone()
        .map_err(|_| (State::CompileFailed, Retry::Never))?;
    let digest = a.sha256.clone();
    let label = label.to_owned();
    let on_invalid = manifest_digest.clone().map_or(Retry::Never, Retry::OnManifestChange);
    let (result, _pipeline) = admission::prepare_blocking(&prep, move || {
        let compiled = compile_bytes(&engine, &bytes, digest).map(|(module, report, duration)| {
            record_wasm_compile_duration(&label, duration.as_secs_f64() * 1000.0);
            Compiled {
                module,
                report,
                label,
                manifest_digest,
                _permit: permit,
            }
        });
        Ok((compiled, pipeline))
    })
    .await
    .map_err(|_| (State::CompileFailed, Retry::Never))?;
    result.map_err(|e| {
        if e.starts_with("sha256 mismatch") {
            (State::DigestMismatch, on_invalid)
        } else {
            (State::CompileFailed, on_invalid)
        }
    })
}

struct Candidate {
    key: String,
    scope: IpReadScope,
    guest: ArcSwapOption<Guest>,
}
struct Guest {
    abandoned: AtomicBool,
    handed_off: AtomicBool,
    generation: Arc<Generation>,
    target: std::sync::Weak<Compiled>,
    task: PluginTaskOwner<1>,
    ready: ArcSwapOption<ModuleEntry>,
    state: Mutex<State>,
}
impl Guest {
    fn retire(&self) {
        self.task.close();
        if self.handed_off.load(Ordering::Acquire) {
            return;
        }
        if let Some(entry) = self.ready.swap(None) {
            entry.retire()
        }
    }
}
impl Drop for Guest {
    fn drop(&mut self) {
        self.retire()
    }
}
impl Candidate {
    fn authorized<'a>(&self, snap: &'a EdgionConfigDataSnapshot) -> Result<&'a Arc<Slot>, State> {
        let raw = snap.get_raw_by_key(&self.key).ok_or(State::Missing)?;
        if self.scope == IpReadScope::Denied
            || (self.scope == IpReadScope::ClusterOnly && raw.spec.visibility != ConfigDataVisibility::Cluster)
        {
            return Err(State::Forbidden);
        }
        if !raw.spec.enable {
            return Err(State::Disabled);
        }
        snap.artifact(&self.key).ok_or(State::Invalid)
    }
    fn selected(&self, snap: &EdgionConfigDataSnapshot, index: usize) -> Option<Selection> {
        let slot = self.authorized(snap).ok()?;
        let guest = self.guest.load();
        let guest = guest.as_ref()?;
        if !Arc::ptr_eq(&guest.generation, &slot.generation) {
            return None;
        }
        let entry = guest.ready.load_full()?;
        // A published replacement can precede the consumer's wake-up. Compare
        // the actual serving entry with the slot, even before guest init starts.
        let retained = entry._artifact.manifest_digest.is_some()
            && (slot.refresh_failed()
                || slot
                    .compiled
                    .load()
                    .as_ref()
                    .is_some_and(|m| !Arc::ptr_eq(m, &entry._artifact)));
        Some(Selection { entry, index, retained })
    }
    fn update(&self, snap: &EdgionConfigDataSnapshot, config: &Arc<WasmConfig>, grant: &CalloutGrant) {
        let Ok(slot) = self.authorized(snap) else {
            if let Some(old) = self.guest.swap(None) {
                old.retire();
            }
            return;
        };
        let old = self.guest.load_full();
        let same = old.as_ref().filter(|g| Arc::ptr_eq(&g.generation, &slot.generation));
        let Some(module) = slot.compiled.load_full() else {
            // Cancellation may already have cleared a superseded snapshot.
            // A ready guest of the same generation moves with a rotated poller.
            if same.is_none() {
                if let Some(old) = self.guest.swap(None) {
                    old.retire();
                }
            }
            return;
        };
        if same.is_some_and(|g| !g.abandoned.load(Ordering::Acquire) && g.target.as_ptr() == Arc::as_ptr(&module)) {
            return;
        }
        // Quiesce the old initializer before copying its last ready entry.
        // Only an authorized refresh of this very candidate may retain it.
        if let Some(old) = &old {
            old.task.close();
        }
        let retained = same.and_then(|g| g.ready.load_full());
        let guest = Arc::new(Guest {
            abandoned: AtomicBool::new(false),
            handed_off: AtomicBool::new(false),
            generation: slot.generation.clone(),
            target: Arc::downgrade(&module),
            task: PluginTaskOwner::new(),
            // Track initialization of the new target independently of the
            // previous ready guest that still serves this candidate.
            state: Mutex::new(State::Preparing),
            ready: ArcSwapOption::from(retained),
        });
        self.guest.store(Some(guest.clone()));
        if let Some(old) = same {
            // Readers may still hold the old Guest. Its borrowed entry
            // remains selectable until they have finished the pointer load.
            old.handed_off.store(true, Ordering::Release);
        }
        drop(old);
        let gate = guest.task.handle();
        let weak = Arc::downgrade(&guest);
        let config = config.clone();
        let grant = grant.clone();
        let current = Self {
            key: self.key.clone(),
            scope: self.scope,
            guest: ArcSwapOption::empty(),
        };
        let key = self.key.clone();
        let valid = move || {
            weak.upgrade().filter(|guest| {
                let allowed = current.authorized(&snapshot()).is_ok_and(|s| {
                    Arc::ptr_eq(&s.generation, &guest.generation)
                        && s.compiled
                            .load()
                            .as_ref()
                            .is_some_and(|m| Arc::as_ptr(m) == guest.target.as_ptr())
                });
                if !allowed {
                    // A narrow-then-widen update may coalesce before the owner
                    // consumes either change. Never strand a stopped job.
                    guest.abandoned.store(true, Ordering::Release);
                    notify(&current.key);
                }
                allowed
            })
        };
        guest.task.handle().spawn(0, async move {
            loop {
                let Ok(permit) = admission::wait_to_prepare().await else {
                    return;
                };
                if valid().is_none() {
                    return;
                }
                let module = module.clone();
                let config = config.clone();
                let grant = grant.clone();
                let active = gate.clone();
                let result = admission::prepare_blocking(&permit, move || {
                    active.with_active(|| ()).ok_or("retired")?;
                    Ok(initialize_guest(
                        module,
                        &config,
                        Arc::new(TickCalloutState::new(grant)),
                        add_production_host_abi,
                    ))
                })
                .await;
                drop(permit);
                let Some(guest) = valid() else { return };
                let retry = !matches!(result, Ok(Ok(_)));
                if gate
                    .with_active(|| {
                        // Serialize the final generation check with an OCI tag
                        // publication. A slow initializer cannot displace the
                        // serving guest after a later manifest was published.
                        let snap = snapshot();
                        let Some(slot) = snap.artifact(&key) else { return };
                        let _publishing = slot.state.lock();
                        if valid().is_none() {
                            return;
                        }
                        *guest.state.lock() = match result {
                            Ok(Ok(prepared)) => {
                                prepared
                                    .entry
                                    .tick_period_ms
                                    .store(prepared.tick_period_ms, Ordering::Release);
                                if let Some(previous) = guest.ready.swap(Some(prepared.entry)) {
                                    previous.retire();
                                }
                                State::Ready
                            }
                            Ok(Err(LoadError::InstanceCapacity)) => State::Capacity,
                            _ => State::GuestInitFailed,
                        };
                        notify(&key);
                    })
                    .is_none()
                    || !retry
                {
                    return;
                }
                drop(guest);
                tokio::time::sleep(Duration::from_secs(LOAD_RETRY_SECS)).await;
            }
        });
    }
}

/// One actual request entry shared by its standalone or attached filters.
pub(crate) struct Deployment {
    pub(crate) index: usize,
    owner_key: String,
    identity: [u8; 32],
    config: Arc<WasmConfig>,
    grant: CalloutGrant,
    candidates: Vec<Candidate>,
    watcher: Mutex<Option<PluginTaskOwner<1>>>,
    active: AtomicBool,
}
/// The identity shared by request and response hooks fixes one immutable
/// candidate list. Keep its authorized position without copying resource names.
pub(in crate::plugins::http::wasm) struct Selection {
    pub(in crate::plugins::http::wasm) entry: Arc<ModuleEntry>,
    index: usize,
    retained: bool,
}

impl Deployment {
    pub(crate) fn new(
        entry: &BoundPluginEntry<'_>,
        config: &WasmConfig,
        grant: CalloutGrant,
    ) -> Result<Arc<Self>, String> {
        let (owner, index) = entry.artifact_owner().ok_or("invalid artifact owner")?;
        let ns = entry.owner_namespace().map_err(|_| "invalid artifact namespace")?;
        let keys = config.artifact_keys(ns)?;
        let proof = config
            .artifact_proof
            .as_ref()
            .filter(|p| p.owner == owner && p.index == index && p.keys == keys && p.scopes.len() == keys.len());
        let candidates = keys
            .into_iter()
            .enumerate()
            .map(|(i, key)| {
                let scope = if key.split_once('/').is_some_and(|(n, _)| n == ns) {
                    IpReadScope::SameNamespace
                } else {
                    match proof.map(|p| p.scopes[i]) {
                        Some(
                            s @ (IpReadScope::GrantAuthorized
                            | IpReadScope::ClusterOnly
                            | IpReadScope::ValidationDisabled),
                        ) => s,
                        _ => IpReadScope::Denied,
                    }
                };
                Candidate {
                    key,
                    scope,
                    guest: ArcSwapOption::empty(),
                }
            })
            .collect();
        let mut guest = config.clone();
        guest.artifact_refs.clear();
        guest.artifact_proof = None;
        let mut hash = FingerprintHasher::new();
        hash.opt_str(owner.namespace.as_deref());
        hash.opt_str(owner.name.as_deref());
        hash.opt_str(owner.uid.as_deref());
        hash.u64(index as u64);
        hash.bytes(&serde_json::to_vec(&guest).map_err(|_| "invalid guest")?);
        Ok(Arc::new(Self {
            index,
            owner_key: match owner.namespace.as_deref() {
                Some(namespace) => format!("{namespace}/{}", owner.name.as_deref().unwrap_or_default()),
                None => owner.name.unwrap_or_default(),
            },
            identity: hash.finish(),
            config: Arc::new(guest),
            grant,
            candidates,
            watcher: Mutex::new(None),
            active: AtomicBool::new(false),
        }))
    }
    pub(crate) fn config(&self) -> &WasmConfig {
        &self.config
    }

    pub(crate) fn select(&self) -> Option<Arc<ModuleEntry>> {
        self.select_for_request().map(|selected| selected.entry)
    }

    pub(in crate::plugins::http::wasm) fn select_for_request(&self) -> Option<Selection> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        self.first_ready(&snapshot())
    }

    fn first_ready(&self, snap: &EdgionConfigDataSnapshot) -> Option<Selection> {
        self.candidates
            .iter()
            .enumerate()
            .find_map(|(i, c)| c.selected(snap, i))
    }

    pub(in crate::plugins::http::wasm) fn decision(&self, selected: &Selection) -> Option<(&'static str, &str)> {
        let code = match (selected.index, selected.retained) {
            (0, false) => return None,
            (0, true) => "retained",
            (_, false) => "fallback",
            (_, true) => "fallback-retained",
        };
        Some((code, &self.candidates.get(selected.index)?.key))
    }
    fn update(self: &Arc<Self>) {
        let snap = snapshot();
        for c in &self.candidates {
            c.update(&snap, &self.config, &self.grant)
        }
        let selected = self.first_ready(&snap).map(|selected| selected.entry);
        for c in &self.candidates {
            if let Some(e) = c.guest.load().as_ref().and_then(|g| g.ready.load_full()) {
                if selected.as_ref().is_none_or(|v| !Arc::ptr_eq(v, &e)) {
                    e.stop_tick()
                }
            }
        }
        if let Some(e) = selected {
            *e.tick_owner.lock() = Arc::downgrade(self);
            e.activate_tick(e.tick_period_ms.load(Ordering::Acquire))
        }
    }
    fn start(self: &Arc<Self>) {
        let owner = PluginTaskOwner::new();
        let gate = owner.handle();
        *self.watcher.lock() = Some(owner);
        let weak = Arc::downgrade(self);
        gate.clone().spawn(0, async move {
            let Some(subscription) = weak.upgrade().map(|d| Subscription::new(&d.candidates)) else {
                return;
            };
            loop {
                let Some(deployment) = weak.upgrade() else { return };
                if gate.with_active(|| deployment.update()).is_none() {
                    return;
                }
                drop(deployment);
                subscription.wake.notified().await;
            }
        });
    }
}

/// Match actual deployment identities across policy views before the swap.
/// The old watcher is quiesced before copying its warm cells. Retirement
/// and new guest work both follow the publication store.
pub(crate) fn publish(
    old: &[Arc<Deployment>],
    new: &[Arc<Deployment>],
    reset: &std::collections::HashSet<String>,
    swap: impl FnOnce(),
) {
    use std::collections::{HashMap, HashSet};
    let old_ids: HashSet<_> = old.iter().map(Arc::as_ptr).collect();
    let new_ids: HashSet<_> = new.iter().map(Arc::as_ptr).collect();
    let added = |d: &Arc<Deployment>| !old_ids.contains(&Arc::as_ptr(d));
    let mut retiring = HashMap::new();
    for d in old.iter().filter(|d| !new_ids.contains(&Arc::as_ptr(d))) {
        d.watcher.lock().take();
        // Quiesce only autonomous rounds. The outgoing view remains usable
        // for request selection until the publication store.
        for c in &d.candidates {
            if let Some(entry) = c.guest.load().as_ref().and_then(|guest| guest.ready.load_full()) {
                *entry.tick_owner.lock() = std::sync::Weak::new();
            }
        }
        retiring.insert(d.identity, d);
    }
    let mut transferred = HashSet::new();
    for d in new.iter().filter(|d| added(d)) {
        if let Some(prev) = retiring.get(&d.identity).filter(|_| !reset.contains(&d.owner_key)) {
            for c in &d.candidates {
                if let Some(guest) = prev
                    .candidates
                    .iter()
                    .find(|v| v.key == c.key && v.scope == c.scope)
                    .and_then(|v| v.guest.load_full())
                {
                    transferred.insert(Arc::as_ptr(&guest));
                    c.guest.store(Some(guest));
                }
            }
        }
        d.active.store(true, Ordering::Release);
    }
    swap();
    for d in old.iter().filter(|d| !new_ids.contains(&Arc::as_ptr(d))) {
        d.active.store(false, Ordering::Release);
        for c in &d.candidates {
            if let Some(guest) = c.guest.swap(None) {
                if !transferred.contains(&Arc::as_ptr(&guest)) {
                    guest.retire()
                }
            }
        }
    }
    for d in new.iter().filter(|d| added(d)) {
        d.start()
    }
}

#[derive(serde::Serialize)]
pub(crate) struct Observation {
    pub(crate) view: String,
    index: usize,
    selected: Option<String>,
    references: Vec<Reference>,
}
#[derive(serde::Serialize)]
struct Reference {
    key: String,
    state: State,
}
impl Deployment {
    pub(crate) fn observation(&self, view: &str, snap: &EdgionConfigDataSnapshot) -> Observation {
        let references: Vec<_> = self
            .candidates
            .iter()
            .map(|c| {
                let state = match c.authorized(snap) {
                    Err(reason) => reason,
                    Ok(slot) => match c
                        .guest
                        .load()
                        .as_ref()
                        .filter(|g| Arc::ptr_eq(&g.generation, &slot.generation))
                    {
                        Some(guest) => {
                            let state = *guest.state.lock();
                            match (guest.ready.load().is_some(), state) {
                                (true, _) => State::Ready,
                                (false, State::Ready) => State::Preparing,
                                (false, state) => state,
                            }
                        }
                        None => match *slot.state.lock() {
                            State::Ready => State::Preparing,
                            state => state,
                        },
                    },
                };
                Reference {
                    key: c.key.clone(),
                    state,
                }
            })
            .collect();
        let selected = references
            .iter()
            .find(|r| r.state == State::Ready)
            .map(|r| r.key.clone());
        Observation {
            view: view.into(),
            index: self.index,
            selected,
            references,
        }
    }
}
pub(crate) fn artifact_status(snap: &EdgionConfigDataSnapshot, key: &str) -> (State, Option<String>) {
    let Some(raw) = snap.get_raw_by_key(key) else {
        return (State::Missing, None);
    };
    let ConfigEntry::WasmArtifact(a) = &raw.spec.data else {
        return (State::Invalid, None);
    };
    if !raw.validate_pre_parse().is_empty() {
        return (State::Invalid, None);
    }
    let state = if !raw.spec.enable {
        State::Disabled
    } else {
        snap.artifact(key).map_or(State::Invalid, |s| *s.state.lock())
    };
    (state, a.sha256.as_deref().map(str::to_ascii_lowercase))
}

#[cfg(test)]
#[path = "../../../../../tests/unit/plugins/http/wasm/vm_manager/artifacts_test.rs"]
pub(in crate::plugins::http::wasm) mod tests;
