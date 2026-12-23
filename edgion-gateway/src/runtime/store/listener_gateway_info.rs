//! Listener-based GatewayInfo Store
//!
//! Maintains a dynamic mapping from listener port to all Gateway/Listener
//! contexts sharing that port. This enables correct route matching when
//! Gateways are added or removed at runtime, without requiring a restart.
//!
//! ## Why This Exists
//!
//! Route matching via `deep_match` → `check_gateway_listener_match` needs the
//! GatewayInfo list for the request's listener port. Baking this list into the
//! proxy listener at startup would cause a Gateway added after startup (sharing
//! an already-bound port) to silently fail route matching. This store is rebuilt
//! on every Gateway change, keeping the list current.
//!
//! ## Performance
//!
//! Uses `ArcSwap` for lock-free reads on the hot path. Rebuilds (writes) happen
//! only on Gateway create/update/delete, which is rare.

use super::super::gateway_info::GatewayInfo;
use super::binding::{Declarations, ListenerBinding, StartupBind};
use crate::observe::metrics::TestType;
use crate::runtime::matching::route::hostname_matches_listener;
use arc_swap::ArcSwap;
use edgion_common::dns::resolver_select::candidate_from_dns_owner;
use edgion_common::dns::DnsLookupFamily;
use edgion_resources::constants::annotations::edgion as annotations;
use edgion_resources::constants::annotations::edgion::{key, ReadAnnotation};
use edgion_resources::listener_key::{resolve_listener_addr, ListenerKey};
use edgion_resources::resources::gateway::gateway_listener_is_explicitly_ineligible;
use edgion_resources::resources::gateway::{AllowedRoutes, ListenerPolicyDigest};
use edgion_resources::resources::refs::dns_fields::DnsResolverOwner;
use edgion_resources::resources::refs::plugin_attachment_fields::{HttpPluginAttachments, PluginAttachmentKey};
use edgion_resources::Gateway;
use kube::ResourceExt;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, OnceLock};

// ============================================================================
// GatewayInfoIndex — pre-built per-port gateway/listener lookup
// ============================================================================

/// Pre-indexed Gateway/Listener lookup for a single port.
/// Built once on Gateway change, used per-request with O(1) lookups.
pub struct GatewayInfoIndex {
    /// Physical listener of this publication. An empty publication may have no key.
    pub(crate) listener_key: Option<ListenerKey>,
    gateways: HashMap<String, GatewayListeners>,
    /// Specificity facts for every listener on this physical key (cross-Gateway scope).
    specificity: HostnameSpecificity,
}

impl GatewayInfoIndex {
    // HTTP and gRPC read host and policy metadata from the current plugin
    // publication. Only listener membership changes need new route tables.
    fn same_members(&self, other: &Self) -> bool {
        self.gateways.len() == other.gateways.len()
            && self.gateways.iter().all(|(key, current)| {
                other.gateways.get(key).is_some_and(|old| {
                    current.by_name.len() == old.by_name.len()
                        && current.by_name.keys().all(|name| old.by_name.contains_key(name))
                })
            })
    }

    fn new(listener_key: Option<ListenerKey>) -> Self {
        Self {
            listener_key,
            gateways: HashMap::new(),
            specificity: HostnameSpecificity::default(),
        }
    }

    fn add(&mut self, gateway_key: String, entry: ListenerEntry) {
        self.specificity.add(entry.hostname.as_deref());
        self.gateways
            .entry(gateway_key)
            .or_insert_with(GatewayListeners::new)
            .add(entry);
    }

    /// Fast path: gateway_key + listener_name → O(1)
    #[inline]
    pub fn get(&self, gateway_key: &str, listener_name: &str) -> Option<&ListenerEntry> {
        self.gateways.get(gateway_key).and_then(|gl| gl.get(listener_name))
    }

    /// An independently published grant can only authorize a matching live policy.
    pub(crate) fn granted_listener(
        &self,
        gateway_key: &str,
        name: &str,
        policy: &ListenerPolicyDigest,
    ) -> Option<&ListenerEntry> {
        let (entry, current_policy) = self.gateways.get(gateway_key)?.by_name.get(name)?;
        (current_policy.as_ref() == Some(policy)).then_some(entry)
    }

    /// Slow path: gateway_key → iterate listeners for hostname matching
    #[inline]
    pub fn get_gateway(&self, gateway_key: &str) -> Option<&GatewayListeners> {
        self.gateways.get(gateway_key)
    }

    /// Apply listener hostname matching and cross-Gateway specificity together.
    #[inline]
    pub(crate) fn listener_owns_hostname(&self, entry: &ListenerEntry, hostname: &str) -> bool {
        let listener_host = entry.hostname.as_deref();
        listener_host.is_none_or(|host| hostname_matches_listener(hostname, host))
            && !self.has_more_specific(hostname, listener_host)
    }

    /// Compare the whole admitted logical inventory for this physical key.
    /// Empty-route and policy-unavailable owners still constrain eligibility;
    /// neither permits a Route to escape to a less-specific Listener.
    pub fn has_more_specific(&self, request_hostname: &str, current_hostname: Option<&str>) -> bool {
        self.specificity.has_more_specific(request_hostname, current_hostname)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.gateways.is_empty()
    }

    /// Iterate over all (gateway_key, GatewayListeners) pairs in this index.
    pub fn iter_gateways(&self) -> impl Iterator<Item = (&str, &GatewayListeners)> {
        self.gateways.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Build an index from owned listener facts without reading another store.
    pub(crate) fn from_entries(key: Option<ListenerKey>, entries: Vec<(String, ListenerEntry)>) -> Self {
        let mut index = Self::new(key);
        for (gateway_key, entry) in entries {
            index.add(gateway_key, entry);
        }
        index
    }

    #[cfg(test)]
    pub(crate) fn from_entries_for_test(entries: Vec<(String, ListenerEntry)>) -> Self {
        Self::from_entries(None, entries)
    }
}

/// All listeners of a single Gateway on one port, with O(1) listener_name lookup.
#[derive(PartialEq)]
pub struct GatewayListeners {
    by_name: HashMap<String, (ListenerEntry, Option<ListenerPolicyDigest>)>,
    all: Vec<ListenerEntry>,
    /// Specificity facts for this Gateway's listeners only (per-Gateway scope).
    specificity: HostnameSpecificity,
}

impl GatewayListeners {
    fn new() -> Self {
        Self {
            by_name: HashMap::new(),
            all: Vec::new(),
            specificity: HostnameSpecificity::default(),
        }
    }

    #[inline]
    pub fn get(&self, listener_name: &str) -> Option<&ListenerEntry> {
        self.by_name.get(listener_name).map(|(entry, _)| entry)
    }

    pub fn iter(&self) -> impl Iterator<Item = &ListenerEntry> {
        self.all.iter()
    }

    /// Check if another listener on this gateway has a more-specific hostname
    /// that also matches `request_hostname`.
    ///
    /// Specificity: exact > wildcard > catch-all (no hostname).
    /// Since `GatewayInfoIndex` is per-port, all entries share the same port
    /// and cross-port checks are unnecessary.
    pub fn has_more_specific(&self, request_hostname: &str, current_hostname: Option<&str>) -> bool {
        self.specificity.has_more_specific(request_hostname, current_hostname)
    }

    fn add(&mut self, entry: ListenerEntry) {
        self.specificity.add(entry.hostname.as_deref());
        if let Some(ref name) = entry.info.listener_name {
            let policy = ListenerPolicyDigest::from_policy(entry.allowed_routes.as_ref());
            self.by_name.insert(name.clone(), (entry.clone(), policy));
        }
        self.all.push(entry);
    }
}

/// Above this many exact listener hostnames, exact lookup switches from a linear
/// ASCII-case-insensitive scan to a hash set. Below it, hashing the request host
/// costs more than comparing a few short strings (measured on the routing-02 fix).
const EXACT_HASH_THRESHOLD: usize = 16;

/// Listener hostname specificity facts, built with the immutable index so the
/// request path does not rescan the whole listener inventory.
///
/// Specificity: exact > wildcard > catch-all (no hostname). Every admitted
/// listener contributes, including listeners that serve no Route or deny the
/// Route's namespace/kind, because they still shadow less-specific listeners.
#[derive(Default, PartialEq)]
struct HostnameSpecificity {
    /// Exact listener hostnames, ASCII-lowercased (exact matching is ASCII-case-insensitive).
    exact: Vec<Box<str>>,
    /// Hash index over `exact`, present only above `EXACT_HASH_THRESHOLD` entries.
    exact_set: Option<HashSet<Box<str>>>,
    /// `*.suffix` listener hostnames, longest first, so the first match is the most specific.
    wildcards: Vec<Box<str>>,
}

impl HostnameSpecificity {
    fn add(&mut self, hostname: Option<&str>) {
        let Some(hostname) = hostname else {
            return;
        };
        if hostname.starts_with("*.") {
            let at = self.wildcards.partition_point(|w| w.len() >= hostname.len());
            self.wildcards.insert(at, hostname.into());
        } else if !hostname.starts_with('*') {
            // A '*' pattern without the '*.' form never matches any hostname.
            let exact: Box<str> = hostname.to_ascii_lowercase().into_boxed_str();
            if let Some(set) = &mut self.exact_set {
                set.insert(exact.clone());
            }
            self.exact.push(exact);
            if self.exact_set.is_none() && self.exact.len() > EXACT_HASH_THRESHOLD {
                self.exact_set = Some(self.exact.iter().cloned().collect());
            }
        }
    }

    fn has_more_specific(&self, request_hostname: &str, current_hostname: Option<&str>) -> bool {
        // Exact already has maximum specificity, regardless of serving-set size.
        if matches!(current_hostname, Some(host) if !host.starts_with("*.")) {
            return false;
        }
        let longest_match = self
            .wildcards
            .iter()
            .find(|wildcard| hostname_matches_listener(request_hostname, wildcard));
        let wildcard_shadows = match (longest_match, current_hostname) {
            (None, _) => false,
            (Some(_), None) => true,
            // A strictly longer wildcard differs from the current one; equal-length
            // wildcards (including the current listener itself) never shadow.
            (Some(wildcard), Some(current)) => wildcard.len() > current.len(),
        };
        wildcard_shadows || self.matches_exact(request_hostname)
    }

    fn matches_exact(&self, request_hostname: &str) -> bool {
        match &self.exact_set {
            // Request hostnames are normally already lowercase, so this is a single
            // allocation-free lookup; mixed case falls back to the linear scan.
            Some(set) if !request_hostname.bytes().any(|byte| byte.is_ascii_uppercase()) => {
                set.contains(request_hostname)
            }
            _ => self
                .exact
                .iter()
                .any(|exact| exact.eq_ignore_ascii_case(request_hostname)),
        }
    }
}

/// A single Listener's pre-built matching info.
/// Combines GatewayInfo (identity/metrics) with the Listener's hostname + allowedRoutes.
#[derive(Clone, Debug, PartialEq)]
pub struct ListenerEntry {
    /// Declared Gateway listener port, retained independently of the physical key.
    pub port: i32,
    pub info: Arc<GatewayInfo>,
    /// Listener hostname constraint (None = catch-all)
    pub hostname: Option<String>,
    /// AllowedRoutes from the Listener spec (for kind/namespace filtering)
    pub allowed_routes: Option<AllowedRoutes>,
}

/// Epoch-consistent pair of the flat and indexed listener maps.
///
/// `flat` and `index` are derived from the same Gateway slice in a single
/// `prepare()` call, and are always swapped together via a single `ArcSwap`
/// store on `ListenerGatewayInfoStore::snapshot`. Readers that need both
/// maps can `load()` once and access both fields from the resulting Arc,
/// guaranteed to belong to the same epoch.
pub(crate) struct ListenerGatewayInfoSnapshot {
    // Startup seals the selected services once. Later publications can only
    // carry forward or retire those identities, never create a new binding.
    bindings: OnceLock<RegisteredListeners>,
    declared_http: HashSet<ListenerKey>,
    isolated_stream_keys: HashSet<ListenerKey>,
    flat: HashMap<ListenerKey, Arc<[Arc<GatewayInfo>]>>,
    index: HashMap<ListenerKey, Arc<GatewayInfoIndex>>,
}

#[derive(Clone)]
struct RegisteredListeners {
    // Fixed at startup, even after the last route target has retired.
    shared_binds: Arc<HashMap<ListenerKey, StartupBind>>,
    active: HashMap<ListenerKey, ListenerBinding>,
}

impl ListenerGatewayInfoSnapshot {
    pub(crate) fn bound_keys(&self) -> impl Iterator<Item = &ListenerKey> {
        self.bindings
            .get()
            .into_iter()
            .flat_map(|bindings| bindings.active.keys())
    }

    /// Called under the same writer lock as Gateway publication.
    pub(crate) fn register(&self, bindings: HashMap<ListenerKey, ListenerBinding>) -> anyhow::Result<()> {
        anyhow::ensure!(
            std::ptr::eq(self, get_listener_gateway_info_store().snapshot().as_ref()),
            "Gateway publication changed during listener startup"
        );
        let shared_binds = bindings
            .iter()
            .filter(|(key, _)| matches!(key.protocol(), "HTTP" | "HTTPS" | "TLS"))
            .map(|(key, binding)| (key.clone(), binding.bind))
            .collect();
        let registered = RegisteredListeners {
            shared_binds: Arc::new(shared_binds),
            active: bindings,
        };
        anyhow::ensure!(self.bindings.set(registered).is_ok(), "Duplicate listener registration");
        Ok(())
    }

    pub(crate) fn reconcile(
        &mut self,
        previous: &Self,
        before: &super::GatewayStore,
        after: &super::GatewayStore,
        reset: &dyn Fn(&str) -> bool,
    ) -> Vec<ListenerKey> {
        let Some(bindings) = previous.bindings.get() else {
            return Vec::new();
        };
        let mut retained = bindings.clone();
        if retained.active.is_empty() {
            self.bindings = OnceLock::from(retained);
            return Vec::new();
        }
        let old = Declarations::collect(before.iter());
        let current = Declarations::collect(after.iter());
        let mut retired = Vec::new();
        retained.active.retain(|key, binding| {
            let keep = binding.reconcile(key, &old, &current, reset, self);
            if !keep {
                retired.push(key.clone());
            }
            keep
        });
        if !retained.active.is_empty() || !retained.shared_binds.is_empty() {
            self.bindings = OnceLock::from(retained);
        }
        retired
    }

    pub(crate) fn index(&self, key: &ListenerKey) -> Option<&GatewayInfoIndex> {
        self.index.get(key).map(Arc::as_ref)
    }

    pub(crate) fn withheld(&self, key: &ListenerKey) -> bool {
        !self.flat.contains_key(key)
            && self
                .bindings
                .get()
                .is_some_and(|bindings| bindings.active.contains_key(key))
    }

    /// A cached policy index can outlive the empty route tables during recovery.
    /// Keep compatible owners in the index, but never grant a bind alias access.
    pub(crate) fn admits_bind(&self, key: &ListenerKey, gateway: &Gateway) -> bool {
        self.bindings
            .get()
            .and_then(|bindings| bindings.shared_binds.get(key))
            .is_none_or(|bind| bind.compatible(gateway))
    }

    /// A suspended service keeps its manager even with an empty route cache.
    pub(crate) fn retained_keys<'a>(&'a self, protocol: &'a str) -> impl Iterator<Item = &'a ListenerKey> {
        self.bound_keys()
            .filter(move |key| key.protocol() == protocol && !self.flat.contains_key(*key))
    }

    /// Isolated declarations preserve existing stream managers without creating new ones.
    pub(crate) fn stream_route_manager_keys(
        &self,
        protocol: &str,
        exists: impl Fn(&ListenerKey) -> bool,
    ) -> Vec<ListenerKey> {
        self.flat
            .keys()
            .filter(|key| key.protocol() == protocol)
            .chain(
                self.retained_keys(protocol)
                    .filter(|key| !self.isolated_stream_keys.contains(*key)),
            )
            .chain(
                self.isolated_stream_keys
                    .iter()
                    .filter(|key| key.protocol() == protocol && exists(key)),
            )
            .cloned()
            .collect()
    }

    /// Withdraw routing eligibility without retiring a continuous binding.
    pub(super) fn withhold(&mut self, key: &ListenerKey) {
        self.flat.remove(key);
        self.index.remove(key);
        if !matches!(key.protocol(), "HTTP" | "HTTPS") {
            self.isolated_stream_keys.insert(key.clone());
        }
    }

    /// Mixed explicit and inherited wildcard declarations can share a logical
    /// key even when Controller admission considered different bind domains.
    /// Keep the existing service closed until a unique compatible owner wins.
    pub(crate) fn single_owner(&mut self, key: &ListenerKey, compatible: impl FnOnce(&str) -> bool) -> Option<&str> {
        let entries = self.flat.get(key)?;
        if !matches!(entries.as_ref(), [owner] if compatible(owner.gateway_key())) {
            self.withhold(key);
            return None;
        }
        self.flat.get(key)?.first().map(|owner| owner.gateway_key())
    }

    fn empty() -> Self {
        Self {
            bindings: OnceLock::new(),
            declared_http: HashSet::new(),
            isolated_stream_keys: HashSet::new(),
            flat: HashMap::new(),
            index: HashMap::new(),
        }
    }
}

pub struct ListenerGatewayInfoStore {
    // Single ArcSwap so that `flat` and `index` are always swapped atomically
    // and one snapshot load observes an epoch-consistent pair.
    snapshot: ArcSwap<ListenerGatewayInfoSnapshot>,
}

#[derive(Default)]
pub(crate) struct ListenerChanges {
    pub http: bool,
    pub tcp: bool,
    pub tls: bool,
    pub udp: bool,
}

impl ListenerChanges {
    pub(crate) fn mark(&mut self, key: &ListenerKey) {
        match key.protocol() {
            "HTTP" | "HTTPS" => self.http = true,
            "TCP" => self.tcp = true,
            "TLS" => self.tls = true,
            "UDP" => self.udp = true,
            _ => {}
        }
    }
}

/// Project an HTTP attachment field into ordered cold plugin keys. An invalid
/// slot (malformed target or invalid owner identity) keeps its position as the
/// empty sentinel, which never names a published plugin: it resolves to the
/// fail-closed missing-reference runtime and can never borrow a same-name plugin.
pub(crate) fn http_attachment_keys(field: HttpPluginAttachments<'_>) -> Vec<String> {
    field
        .entries()
        .into_iter()
        .map(|entry| entry.map_or_else(|_| String::new(), PluginAttachmentKey::into_key))
        .collect()
}

/// Canonical cold projection used by listener inventory and request publication.
pub(crate) fn gateway_listener_entries(gateway: &Gateway) -> Vec<(ListenerKey, ListenerEntry)> {
    let mut entries = Vec::new();
    let gateway_namespace = gateway.metadata.namespace.clone();
    let gateway_name = gateway.name_any();

    let Some(listeners) = &gateway.spec.listeners else {
        return entries;
    };

    let gateway_annotations = gateway.metadata.annotations.as_ref();

    let metrics_test_key = gateway_annotations
        .and_then(|map| map.get(annotations::METRICS_TEST_KEY))
        .cloned();
    let metrics_test_type = gateway_annotations
        .and_then(|map| map.get(annotations::METRICS_TEST_TYPE))
        .map(|s| TestType::from_str(s));

    let require_sni_host_match = gateway.annotation(key::REQUIRE_SNI_HOST_MATCH).map(|v| v == "true");

    let plugin_store_keys = http_attachment_keys(HttpPluginAttachments::Gateway(gateway));

    // Precompute the gateway-layer DNS resolver candidate from the two
    // `edgion.io/dns-resolver{,-ref}` annotations, so AI endpoint and external
    // jump resolution reads it off GatewayInfo without re-parsing.
    let dns_resolver_candidate = candidate_from_dns_owner(DnsResolverOwner::Gateway(gateway));
    let dns_lookup_family = DnsLookupFamily::from_annotation(gateway.annotation(key::DNS_LOOKUP_FAMILY)).transpose();
    if let Some(Err(error)) = dns_lookup_family {
        tracing::warn!(component = "listener_gateway_info", gateway = %gateway_name, error,
            "Invalid DNS family annotation; affected DNS queries will fail");
    }

    for listener in listeners {
        // Native conditions can be positive before shared admission.
        // A class or config update alone must not activate this owner.
        if gateway.spec.shared_listener_admission_pending
            || gateway_listener_is_explicitly_ineligible(gateway, &listener.name)
        {
            continue;
        }

        let addr = resolve_listener_addr(gateway, listener.port);
        let key = ListenerKey::new(addr, &listener.protocol);
        let gi = Arc::new(GatewayInfo::new(
            gateway_namespace.clone(),
            gateway_name.clone(),
            Some(listener.name.clone()),
            metrics_test_key.clone(),
            metrics_test_type.clone(),
            require_sni_host_match,
            plugin_store_keys.clone(),
            dns_resolver_candidate.clone(),
            dns_lookup_family,
        ));

        let entry = ListenerEntry {
            port: listener.port,
            info: Arc::clone(&gi),
            hostname: listener.hostname.clone(),
            allowed_routes: listener.allowed_routes.clone(),
        };

        entries.push((key, entry));
    }
    entries
}

impl ListenerGatewayInfoStore {
    pub fn new() -> Self {
        Self {
            snapshot: ArcSwap::from_pointee(ListenerGatewayInfoSnapshot::empty()),
        }
    }

    /// Get all GatewayInfo contexts for a given listener key.
    ///
    /// Returns an empty Vec (behind Arc) if the key has no registered Gateways.
    /// Listener construction and diagnostics use this flat view; request route
    /// matching uses the full index in its captured listener publication.
    #[inline]
    pub fn get(&self, key: &ListenerKey) -> Arc<[Arc<GatewayInfo>]> {
        let snap = self.snapshot.load();
        snap.flat.get(key).cloned().unwrap_or_else(|| Arc::from(Vec::new()))
    }

    /// Get the pre-built GatewayInfoIndex for a given listener key.
    ///
    /// Returns an empty index if the key has no registered Gateways.
    /// Hot-path call: O(1) ArcSwap load + HashMap get.
    #[inline]
    pub fn get_index(&self, key: &ListenerKey) -> Arc<GatewayInfoIndex> {
        #[cfg(test)]
        if let Some(index) = TEST_INDEX_OVERRIDES.with(|overrides| overrides.borrow().get(key).cloned()) {
            return index;
        }
        let snap = self.snapshot.load();
        snap.index
            .get(key)
            .cloned()
            .unwrap_or_else(|| Arc::new(GatewayInfoIndex::new(Some(key.clone()))))
    }

    /// Return all listener keys that have at least one registered Gateway/Listener.
    pub fn all_listener_keys(&self) -> Vec<ListenerKey> {
        let snap = self.snapshot.load();
        snap.flat.keys().cloned().collect()
    }

    /// Use one generation for eligibility and lifetime, including during repair.
    pub(crate) fn http_route_manager_keys(&self) -> (Vec<ListenerKey>, HashSet<ListenerKey>) {
        let snap = self.snapshot.load();
        let mut declared = snap.declared_http.clone();
        declared.extend(
            snap.bound_keys()
                .filter(|key| matches!(key.protocol(), "HTTP" | "HTTPS"))
                .cloned(),
        );
        (
            snap.flat
                .keys()
                .filter(|key| matches!(key.protocol(), "HTTP" | "HTTPS"))
                .cloned()
                .collect(),
            declared,
        )
    }

    pub(crate) fn snapshot(&self) -> Arc<ListenerGatewayInfoSnapshot> {
        self.snapshot.load_full()
    }

    pub(crate) fn prepare<'a>(
        gateways: impl IntoIterator<Item = &'a Gateway>,
        blocked: HashSet<ListenerKey>,
    ) -> ListenerGatewayInfoSnapshot {
        let mut declared_http = HashSet::new();
        let mut isolated_stream_keys = HashSet::new();
        let mut port_map: HashMap<ListenerKey, Vec<Arc<GatewayInfo>>> = HashMap::new();
        let mut index_map: HashMap<ListenerKey, GatewayInfoIndex> = HashMap::new();

        for gateway in gateways {
            for listener in gateway
                .spec
                .listeners
                .iter()
                .flatten()
                .take(edgion_resources::resources::gateway::MAX_GATEWAY_LISTENERS)
            {
                let key = ListenerKey::new(resolve_listener_addr(gateway, listener.port), &listener.protocol);
                match key.protocol() {
                    "HTTP" | "HTTPS" => {
                        declared_http.insert(key);
                    }
                    "TCP" => {
                        isolated_stream_keys.insert(key);
                    }
                    "TLS" if blocked.contains(&key) || is_listener_conflicted(gateway, &listener.name) => {
                        isolated_stream_keys.insert(key);
                    }
                    _ => {}
                }
            }
            for (key, entry) in gateway_listener_entries(gateway) {
                port_map.entry(key.clone()).or_default().push(Arc::clone(&entry.info));
                let gateway_key = entry.info.gateway_key().to_owned();
                index_map
                    .entry(key)
                    .or_insert_with_key(|key| GatewayInfoIndex::new(Some(key.clone())))
                    .add(gateway_key, entry);
            }
        }

        let flat_arc_map: HashMap<ListenerKey, Arc<[Arc<GatewayInfo>]>> = port_map
            .into_iter()
            .map(|(key, infos)| (key, Arc::from(infos)))
            .collect();

        let index_arc_map: HashMap<ListenerKey, Arc<GatewayInfoIndex>> = index_map
            .into_iter()
            .map(|(key, index)| (key, Arc::new(index)))
            .collect();

        isolated_stream_keys.retain(|key| !flat_arc_map.contains_key(key));
        ListenerGatewayInfoSnapshot {
            bindings: OnceLock::new(),
            declared_http,
            isolated_stream_keys,
            flat: flat_arc_map,
            index: index_arc_map,
        }
    }

    /// Publish eligible and isolated keys together with the logical listener index.
    pub(crate) fn publish(&self, next: ListenerGatewayInfoSnapshot) -> ListenerChanges {
        let next = Arc::new(next);
        let listener_count = next.flat.len();
        let total_entries: usize = next.flat.values().map(|v| v.len()).sum();
        let previous = self.snapshot.swap(Arc::clone(&next));
        tracing::info!(
            component = "listener_gateway_info_store",
            listeners = listener_count,
            gateway_listener_entries = total_entries,
            "Rebuilt listener GatewayInfo store"
        );
        // Changes to logical membership and allowedRoutes may affect
        // selection even if the underlying socket key is unchanged.
        let mut changes = ListenerChanges {
            http: previous.declared_http != next.declared_http,
            ..Default::default()
        };
        for key in previous
            .isolated_stream_keys
            .symmetric_difference(&next.isolated_stream_keys)
        {
            changes.mark(key);
        }
        for key in previous.index.keys().filter(|key| !next.index.contains_key(*key)) {
            changes.mark(key);
        }
        for (key, index) in &next.index {
            if previous.index.get(key).is_none_or(|old| match key.protocol() {
                "HTTP" | "HTTPS" => !old.same_members(index),
                _ => old.gateways != index.gateways,
            }) {
                changes.mark(key);
            }
        }
        changes
    }
}

#[cfg(test)]
include!("../../../tests/support/runtime/store/listener_gateway_info_test/367_macro_invocation.rs");

#[cfg(test)]
include!("../../../tests/support/runtime/store/listener_gateway_info_test/375_struct_item.rs");

#[cfg(test)]
include!("../../../tests/support/runtime/store/listener_gateway_info_test/382_impl_item.rs");

#[cfg(test)]
include!("../../../tests/support/runtime/store/listener_gateway_info_test/394_impl_item.rs");

#[derive(Debug, Clone, serde::Serialize)]
pub struct ListenerGatewayInfoStats {
    pub binding_count: usize,
    pub binding_keys: Vec<ListenerKey>,
    pub listener_count: usize,
    pub total_entries: usize,
}

impl ListenerGatewayInfoStore {
    /// Collect size statistics for leak-detection tests.
    pub fn stats(&self) -> ListenerGatewayInfoStats {
        let snap = self.snapshot.load();
        let total: usize = snap.flat.values().map(|v| v.len()).sum();
        let mut binding_keys: Vec<_> = snap.bound_keys().cloned().collect();
        binding_keys.sort();
        ListenerGatewayInfoStats {
            binding_count: binding_keys.len(),
            binding_keys,
            listener_count: snap.flat.len(),
            total_entries: total,
        }
    }
}

impl Default for ListenerGatewayInfoStore {
    fn default() -> Self {
        Self::new()
    }
}

pub fn format_gateway_key(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", namespace, name)
    }
}

pub(crate) fn is_listener_conflicted(gateway: &Gateway, listener_name: &str) -> bool {
    edgion_resources::resources::gateway::gateway_listener_is_conflicted(gateway, listener_name)
}

static GLOBAL_LISTENER_GATEWAY_INFO_STORE: LazyLock<ListenerGatewayInfoStore> =
    LazyLock::new(ListenerGatewayInfoStore::new);

/// Get a reference to the global ListenerGatewayInfoStore
pub fn get_listener_gateway_info_store() -> &'static ListenerGatewayInfoStore {
    &GLOBAL_LISTENER_GATEWAY_INFO_STORE
}

#[cfg(test)]
#[path = "../../../tests/unit/runtime/store/listener_gateway_info_test.rs"]
mod tests;
