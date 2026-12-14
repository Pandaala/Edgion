//! Process-local artifact and guest lifetimes. Only cold publication and
//! preparation write these cells. Requests only borrow a snapshot and load Arcs.
use super::super::admission;
use super::*;
use crate::plugins::runtime::edgion_config_data::{
    capture_global_edgion_config_data_snapshot as snapshot, EdgionConfigDataSnapshot,
};
use edgion_common::link_sys_core::{fingerprint::*, outbound_tls::*};
use edgion_resources::{
    refs::{artifact::ArtifactFields, outbound_tls::BoundLocalTlsSelection},
    resources::{
        edgion_config_data::{ConfigDataVisibility, ConfigEntry},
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
    module: Module,
    report: edgion_wasm::CompatibilityReport,
    label: String,
    _permit: OwnedSemaphorePermit,
}

pub(crate) struct Slot {
    fingerprint: [u8; 32],
    task: PluginTaskOwner<1>,
    started: AtomicBool,
    compiled: ArcSwapOption<Compiled>,
    state: Mutex<State>,
    defaults: Arc<GlobalOutboundTlsSnapshot>,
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
        a: &edgion_resources::resources::edgion_config_data::WasmArtifact,
        previous: Option<&Arc<Self>>,
        defaults: Arc<GlobalOutboundTlsSnapshot>,
    ) -> Option<Arc<Self>> {
        let mut hash = FingerprintHasher::new();
        hash.opt_str(raw.metadata.uid.as_deref());
        // A rotation can change only the signed query. Never reuse a ready
        // slot after the bound URL is withdrawn or fails validation.
        // A public-to-private migration also changes the compiled metric label.
        hash.u64(u64::from(a.url_secret_ref.is_some()));
        hash.bytes(a.effective_url().ok()?.as_str().as_bytes());
        hash.bytes(a.sha256.to_ascii_lowercase().as_bytes());
        let mut fetch = a.fetch.clone();
        let tls = fetch.as_mut().and_then(|f| f.tls.take());
        hash.bytes(&serde_json::to_vec(&fetch).ok()?);
        hash_tls_policy(&mut hash, tls.as_ref());
        hash_tls_material(&mut hash, tls.as_ref());
        let local = tls.as_ref().filter(|t| t.enabled).map(|t| &t.outbound);
        hash_tls_inheritance(&mut hash, local, &defaults);
        let fingerprint = hash.finish();
        if let Some(old) = previous.filter(|old| old.fingerprint == fingerprint) {
            return Some((*old).clone());
        }
        Some(Arc::new(Self {
            fingerprint,
            task: PluginTaskOwner::new(),
            started: AtomicBool::new(false),
            compiled: ArcSwapOption::empty(),
            state: Mutex::new(State::Preparing),
            defaults,
        }))
    }
    pub(crate) fn cancel(&self) {
        self.task.close();
        // Old IP snapshots may outlive this slot. Active guests hold their own Arc.
        self.compiled.store(None);
    }
    pub(crate) fn start(self: &Arc<Self>, key: &str, raw: Arc<EdgionConfigData>) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let defaults = self.defaults.clone();
        let key = key.to_owned();
        let gate = self.task.handle();
        if !self.task.handle().spawn(0, async move {
            loop {
                let result = prepare(&raw, &defaults).await;
                let retry = matches!(result, Err((_, true)));
                let Some(slot) = weak.upgrade() else { return };
                if gate
                    .with_active(|| {
                        *slot.state.lock() = match result {
                            Ok(module) => {
                                slot.compiled.store(Some(Arc::new(module)));
                                State::Ready
                            }
                            Err((state, _)) => state,
                        };
                        notify(&key);
                    })
                    .is_none()
                    || !retry
                {
                    return;
                }
                drop(slot);
                tokio::time::sleep(Duration::from_secs(LOAD_RETRY_SECS)).await;
            }
        }) {
            self.started.store(false, Ordering::Release);
        }
    }
}

async fn prepare(raw: &EdgionConfigData, defaults: &GlobalOutboundTlsSnapshot) -> Result<Compiled, (State, bool)> {
    let invalid = (State::Invalid, false);
    let denied = (State::Forbidden, false);
    let capacity = (State::Capacity, true);
    let ConfigEntry::WasmArtifact(a) = &raw.spec.data else {
        return Err(invalid);
    };
    let source = a.source().map_err(|_| invalid)?;
    let fetch = source.fetch.as_ref();
    if fetch.is_some_and(|f| {
        f.auth_header_secret_ref.is_some()
            && f.resolved_auth_header
                .as_ref()
                .is_none_or(|v| v.is_empty() || reqwest::header::HeaderValue::from_str(v).is_err())
    }) {
        return Err(denied);
    }
    let permit = admission::artifact_permits()
        .try_acquire_owned()
        .map_err(|_| capacity)?;
    let client = {
        let fields = ArtifactFields::new(raw).ok_or(invalid)?;
        let proof = validate_local_tls_selection(BoundLocalTlsSelection::artifact(&fields)).map_err(|_| denied)?;
        validate_active_tls_inheritance(&proof, defaults).map_err(|_| denied)?;
        prepare_url_client(fetch, &proof, defaults).map_err(|_| denied)?
    };
    let bytes = fetch_url_round(
        url_fetch_permits(),
        source.url.as_deref().ok_or(invalid)?,
        fetch,
        Some(&Ok(client)),
    )
    .await
    .map_err(|failure| (State::FetchFailed, matches!(failure, FetchFailure::Retry(_))))?;
    let prep = admission::wait_to_prepare().await.map_err(|_| capacity)?;
    let engine = global_vm_manager()
        .engine
        .clone()
        .map_err(|_| (State::CompileFailed, false))?;
    let digest = a.sha256.clone();
    let label = if a.url_secret_ref.is_some() {
        "url:secret".to_owned()
    } else {
        source.metrics_label()
    };
    admission::prepare_blocking(&prep, move || {
        let (module, report, duration) = compile_bytes(&engine, &bytes, Some(digest))?;
        record_wasm_compile_duration(&label, duration.as_secs_f64() * 1000.0);
        Ok(Compiled {
            module,
            report,
            label,
            _permit: permit,
        })
    })
    .await
    .map_err(|e| {
        if e.starts_with("sha256 mismatch") {
            (State::DigestMismatch, false)
        } else {
            (State::CompileFailed, false)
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
    slot: std::sync::Weak<Slot>,
    task: PluginTaskOwner<1>,
    ready: ArcSwapOption<ModuleEntry>,
    state: Mutex<State>,
}
impl Guest {
    fn retire(&self) {
        self.task.close();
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
    fn selected(&self, snap: &EdgionConfigDataSnapshot) -> Option<Arc<ModuleEntry>> {
        let slot = self.authorized(snap).ok()?;
        let guest = self.guest.load();
        let guest = guest.as_ref()?;
        if guest.slot.as_ptr() != Arc::as_ptr(slot) {
            return None;
        }
        guest.ready.load_full()
    }
    fn update(&self, snap: &EdgionConfigDataSnapshot, config: &Arc<WasmConfig>, grant: &CalloutGrant) {
        let slot = self.authorized(snap).ok();
        if let Some(old) = self.guest.load_full() {
            if !old.abandoned.load(Ordering::Acquire) && slot.is_some_and(|v| Arc::as_ptr(v) == old.slot.as_ptr()) {
                return;
            }
            self.guest.store(None);
            old.retire();
        }
        let Some(slot) = slot else { return };
        let Some(module) = slot.compiled.load_full() else {
            return;
        };
        let guest = Arc::new(Guest {
            abandoned: AtomicBool::new(false),
            slot: Arc::downgrade(slot),
            task: PluginTaskOwner::new(),
            ready: ArcSwapOption::empty(),
            state: Mutex::new(State::Preparing),
        });
        self.guest.store(Some(guest.clone()));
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
                let allowed = current
                    .authorized(&snapshot())
                    .is_ok_and(|s| Arc::as_ptr(s) == guest.slot.as_ptr());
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
                    let input = GuestInput {
                        engine: module.module.engine().clone(),
                        module: module.module.clone(),
                        compatibility: module.report.clone(),
                        label: module.label.clone(),
                        artifact: Some(module),
                    };
                    Ok(initialize_guest(
                        input,
                        &config,
                        Arc::new(TickCalloutState::new(grant)),
                        None,
                        add_production_host_abi,
                    ))
                })
                .await;
                drop(permit);
                let Some(guest) = valid() else { return };
                let retry = matches!(result, Ok(Err(LoadError::InstanceCapacity)));
                if gate
                    .with_active(|| {
                        *guest.state.lock() = match result {
                            Ok(Ok(prepared)) => {
                                prepared
                                    .entry
                                    .tick_period_ms
                                    .store(prepared.tick_period_ms, Ordering::Release);
                                guest.ready.store(Some(prepared.entry));
                                State::Ready
                            }
                            _ if retry => State::Capacity,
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
        guest.artifact_refs = None;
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
    pub(crate) fn select(&self) -> Option<Arc<ModuleEntry>> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        let snap = snapshot();
        self.candidates.iter().find_map(|c| c.selected(&snap))
    }
    fn update(self: &Arc<Self>) {
        let snap = snapshot();
        for c in &self.candidates {
            c.update(&snap, &self.config, &self.grant)
        }
        let selected = self.candidates.iter().find_map(|c| c.selected(&snap));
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
                    Ok(slot) => match c.guest.load().as_ref().filter(|g| g.slot.as_ptr() == Arc::as_ptr(slot)) {
                        Some(guest) => {
                            let state = *guest.state.lock();
                            if state == State::Ready && guest.ready.load().is_none() {
                                State::Preparing
                            } else {
                                state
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
    (state, Some(a.sha256.to_ascii_lowercase()))
}

#[cfg(test)]
#[path = "../../../../../tests/unit/plugins/http/wasm/vm_manager/artifacts_test.rs"]
mod tests;
