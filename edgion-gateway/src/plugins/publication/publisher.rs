//! Serialized cold-path inputs and atomic policy/executable publication.

use edgion_resources::resources::refs::gateway_class_fields::GatewayClassParametersRef;
use edgion_resources::resources::refs::plugin_attachment_fields::HttpPluginAttachments;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Weak};

use arc_swap::ArcSwap;
use parking_lot::Mutex;
use serde::Serialize;

use crate::plugins::http::CompiledPlugins;
use crate::plugins::runtime::gateway_api_filters::extension_ref::extension_ref_key;
use crate::routes::grpc::GrpcPortRouteManager;
use crate::routes::http::routes_mgr::HttpPortRouteManager;
use edgion_resources::resources::edgion_plugins::EdgionPlugin;
use edgion_resources::resources::http_route_ai_admission::{ai_rule_invalid_reason, AiProxyAdmission};
use edgion_resources::resources::plugin_policy::{CompiledPluginPolicy, PluginFamily, PluginPolicyAction};
use edgion_resources::resources::refs::plugin_target::{classify, PluginTarget};
use edgion_resources::resources::refs::route_fields::HttpRouteExtensionRefs;

use edgion_resources::{EdgionGatewayConfig, EdgionPlugins, EdgionStreamPlugins, GatewayClass, HTTPRoute, ListenerKey};

use super::inputs::{effective_http_rules, GatewayInput, RouteInput, RouteKind};
use super::views::{
    ConnectionView, GatewayScope, HttpListenerPublication, ListenerTopology, PluginPublication, PluginScope,
    PublicationInventory, PublicationStats, RuleAccess, RuleAdmission,
};
use crate::plugins::http::plugin_generation::PluginGeneration;
use crate::plugins::runtime::entry_bundle::EntryDemand;
use crate::plugins::stream::plugin_generation::{StreamEntryDemand, StreamPluginGeneration, StreamStages};
use crate::routes::grpc::DomainGrpcRouteRules;
use crate::routes::http::routes_mgr::DomainRouteRules;
use crate::runtime::store::listener_gateway_info::{http_attachment_keys, GatewayInfoIndex, ListenerEntry};
use edgion_resources::path_normalization::PathNormalizationConfig;

mod route_membership;
mod selection;
use route_membership::{update_public_owners, ClassRoutes, RouteDelta};
use selection::Selection;

static PUBLISHER: LazyLock<PluginPublisher> = LazyLock::new(PluginPublisher::new);

pub(crate) fn global_publisher() -> &'static PluginPublisher {
    &PUBLISHER
}

type HttpTables = HashMap<ListenerKey, (Weak<HttpPortRouteManager>, Arc<DomainRouteRules>)>;

pub(crate) struct PluginPublisher {
    // Cold writers only. A shared TLS change also serializes the preparation
    // before composition, without taking the inputs lock into another store.
    writers: Mutex<()>,
    state: Mutex<Inputs>,
    publication: ArcSwap<PluginPublication>,
}

/// A batch publishes its strongest required change.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum PublicationChange {
    Unchanged,
    PreserveCache,
    InvalidateCache,
}

impl PublicationChange {
    fn from_plugin_edit(changed: bool) -> Self {
        if changed {
            Self::InvalidateCache
        } else {
            Self::Unchanged
        }
    }
}

#[derive(Default)]
struct Inputs {
    #[cfg(feature = "wasm")]
    artifact_resets: HashSet<String>,
    class_policies: HashMap<String, ClassPolicy>,
    gateway_configs: HashMap<String, Arc<EdgionGatewayConfig>>,
    gateway_classes: HashMap<String, Arc<GatewayClass>>,
    // Physical targets survive all Gateway and GatewayClass publications.
    listener_configs: HashMap<ListenerKey, Option<String>>,
    gateways: HashMap<String, GatewayInput>,
    gateway_versions: HashMap<String, u64>,
    routes: HashMap<(RouteKind, String), RouteInput>,
    http_tables: HttpTables,
    grpc_tables: HashMap<ListenerKey, (Weak<GrpcPortRouteManager>, Arc<DomainGrpcRouteRules>)>,
    http_sources: HashMap<String, Arc<EdgionPlugins>>,
    stream_sources: HashMap<String, Arc<EdgionStreamPlugins>>,
    http_latest: HashMap<String, u64>,
    http_generations: HashMap<u64, PluginGeneration>,
    stream_ids: HashMap<String, u64>,
    stream_generations: HashMap<String, StreamPluginGeneration>,
    selected: HashMap<String, HashMap<String, Selection>>,
    signatures: HashMap<String, ScopeSignature>,
    class_routes: HashMap<String, ClassRoutes>,
    public_owners: HashMap<ListenerKey, HashMap<String, usize>>,
    next_id: u64,
}

struct ClassPolicy {
    config: Option<Arc<EdgionGatewayConfig>>,
    available: bool,
    /// Only an explicit, valid policy has restrictions to evaluate.
    policy: Option<Arc<CompiledPluginPolicy>>,
}

#[derive(PartialEq, Eq)]
struct ScopeSignature {
    path_policy: PathNormalizationConfig,
    available: bool,
    config: usize,
    policy: Arc<CompiledPluginPolicy>,
    globals: Vec<String>,
    http: HashMap<String, PluginTarget<u64>>,
    stream: HashMap<String, (Option<u64>, StreamStages)>,
}

struct ScopePlan {
    signature: ScopeSignature,
    config: Option<Arc<EdgionGatewayConfig>>,
}

pub(crate) fn same_source<T: Serialize>(left: &Arc<T>, right: &Arc<T>) -> bool {
    Arc::ptr_eq(left, right)
        || (!edgion_resources::redact::redact_active()
            && matches!((serde_json::to_value(left.as_ref()), serde_json::to_value(right.as_ref())), (Ok(a), Ok(b)) if a == b))
}

/// Compare wire inputs after removing only the version stamped by List/Watch.
/// Keep all operator metadata, controller-resolved material and status proofs.
pub(crate) fn same_source_except_sync_version<T: Serialize>(left: &Arc<T>, right: &Arc<T>) -> bool {
    fn transport_value<T: Serialize>(resource: &T) -> Option<serde_json::Value> {
        let mut value = serde_json::to_value(resource).ok()?;
        if let Some(metadata) = value.get_mut("metadata").and_then(|meta| meta.as_object_mut()) {
            if let Some(annotations) = metadata.get_mut("annotations").and_then(|a| a.as_object_mut()) {
                annotations.remove(edgion_resources::constants::annotations::edgion::SYNC_VERSION);
                if annotations.is_empty() {
                    metadata.remove("annotations");
                }
            }
        }
        Some(value)
    }
    Arc::ptr_eq(left, right)
        || (!edgion_resources::redact::redact_active()
            && matches!((transport_value(left.as_ref()), transport_value(right.as_ref())), (Some(a), Some(b)) if a == b))
}

fn replace_sources<T: Serialize>(current: &mut HashMap<String, Arc<T>>, mut incoming: HashMap<String, Arc<T>>) {
    for (key, source) in &mut incoming {
        if let Some(old) = current.get(key).filter(|old| same_source(old, source)) {
            *source = Arc::clone(old);
        }
    }
    *current = incoming;
}

fn update_sources<T: Serialize>(
    current: &mut HashMap<String, Arc<T>>,
    incoming: HashMap<String, Arc<T>>,
    removed: &HashSet<String>,
) {
    current.retain(|key, _| !removed.contains(key));
    for (key, source) in incoming {
        if current.get(&key).is_none_or(|old| !same_source(old, &source)) {
            current.insert(key, source);
        }
    }
}

macro_rules! source_callbacks {
    ($replace:ident, $update:ident, $field:ident, $ty:ty) => {
        pub fn $replace(&self, incoming: HashMap<String, Arc<$ty>>) {
            self.change(|state| {
                replace_sources(&mut state.$field, incoming);
                state.refresh_class_policies();
            });
        }
        pub fn $update(&self, incoming: HashMap<String, Arc<$ty>>, removed: &HashSet<String>) {
            self.change(|state| {
                update_sources(&mut state.$field, incoming, removed);
                state.refresh_class_policies();
            });
        }
    };
}

impl Default for PluginPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginPublisher {
    pub fn new() -> Self {
        // Initialize empty tables on the cold path, including an initially empty publisher.
        drop(HttpListenerPublication::empty());
        Self {
            writers: Mutex::new(()),
            state: Mutex::new(Inputs::default()),
            publication: ArcSwap::from_pointee(PluginPublication {
                cache_epoch: crate::response_cache::current_epoch(),
                ..PluginPublication::default()
            }),
        }
    }

    pub fn snapshot(&self) -> Arc<PluginPublication> {
        self.publication.load_full()
    }

    /// Register the selected sockets once, before any service starts accepting traffic.
    pub(crate) fn bind_listener_configs(
        &self,
        targets: HashMap<ListenerKey, Option<String>>,
        admits_bind: impl Fn(&str, &ListenerKey) -> bool,
    ) {
        self.change(|state| {
            state.listener_configs = targets;
            // The initial Gateway list predates service selection. A class can
            // disappear before startup without a new Gateway publication.
            for (name, gateway) in &mut state.gateways {
                gateway.listeners.retain(|listener| admits_bind(name, &listener.key));
            }
        });
    }

    /// Callers pass owned facts. HTTP/GRPC writers retain their rebuild mutex
    /// through commit; all other store/entry guards must be released first.
    /// Lock order is route rebuild -> publisher, never the reverse. Nothing
    /// below reads ClientCache, a route manager or another runtime store.
    fn change(&self, edit: impl FnOnce(&mut Inputs)) {
        self.publish(|state| {
            edit(state);
            PublicationChange::InvalidateCache
        });
    }

    fn publish(&self, edit: impl FnOnce(&mut Inputs) -> PublicationChange) {
        self.publish_edit(|state| (edit(state), None));
    }

    fn publish_edit(&self, edit: impl FnOnce(&mut Inputs) -> (PublicationChange, Option<RouteDelta>)) {
        let writer = self.writers.lock();
        self.commit(writer, edit);
    }

    fn commit(
        &self,
        writer: parking_lot::MutexGuard<'_, ()>,
        edit: impl FnOnce(&mut Inputs) -> (PublicationChange, Option<RouteDelta>),
    ) {
        let mut state = self.state.lock();
        let (change, delta) = edit(&mut state);
        let previous = self.publication.load_full();
        if matches!(change, PublicationChange::Unchanged)
            && (previous.cache_epoch.is_active() || crate::response_cache::process_store().is_none())
        {
            return;
        }
        let mut next = state.compose(&previous, delta.as_ref());
        let (epoch, retired_cache) =
            if matches!(change, PublicationChange::InvalidateCache) || !previous.cache_epoch.is_active() {
                crate::response_cache::advance_epoch()
            } else {
                (previous.cache_epoch.clone(), Default::default())
            };
        next.stamp_cache_epoch(epoch);
        #[cfg(feature = "wasm")]
        if delta.is_some() && state.artifact_resets.is_empty() && Arc::ptr_eq(&previous.inventory, &next.inventory) {
            // compose retains the inventory only when every class reused its plugin views.
            self.publication.store(Arc::new(next));
        } else {
            let old = previous.deployments();
            let new = next.deployments();
            crate::plugins::http::wasm::vm_manager::artifacts::publish(
                &old,
                &new,
                &std::mem::take(&mut state.artifact_resets),
                || self.publication.store(Arc::new(next)),
            );
        }
        #[cfg(not(feature = "wasm"))]
        self.publication.store(Arc::new(next));
        drop(state);
        drop(writer);
        drop(retired_cache);
    }

    pub(crate) fn publish_gateway_configs(
        &self,
        incoming: HashMap<String, Arc<EdgionGatewayConfig>>,
        removed: Option<&HashSet<String>>,
        prepare: impl FnOnce() -> (bool, Option<HttpTables>),
    ) {
        let writer = self.writers.lock();
        let (tls_changed, tables) = prepare();
        self.commit(writer, |state| {
            if let Some(tables) = tables {
                state.http_tables = tables;
            }
            match removed {
                None => replace_sources(&mut state.gateway_configs, incoming),
                Some(keys) => update_sources(&mut state.gateway_configs, incoming, keys),
            }
            if tls_changed {
                let affected: HashSet<_> = state
                    .http_generations
                    .iter_mut()
                    .filter_map(|(id, generation)| generation.invalidate_outbound_tls().then_some(*id))
                    .collect();
                // A class can retain an earlier executable behind a rejected
                // update. Revalidate both without forgetting its admission mask.
                state.signatures.retain(|class, _| {
                    !state.selected.get(class).is_some_and(|selected| {
                        selected
                            .values()
                            .any(|s| affected.contains(&s.latest) || affected.contains(&s.executable))
                    })
                });
            }
            state.refresh_class_policies();
            (PublicationChange::InvalidateCache, None)
        });
    }
    source_callbacks!(
        replace_gateway_classes,
        update_gateway_classes,
        gateway_classes,
        GatewayClass
    );

    pub fn replace_gateways_after_deletes(
        &self,
        incoming: HashMap<String, GatewayInput>,
        was_deleted: &dyn Fn(&str) -> bool,
    ) {
        self.publish_gateways(incoming, |key, batch| !batch.contains_key(key) || was_deleted(key));
    }

    pub fn update_gateways(&self, incoming: HashMap<String, GatewayInput>, reset: &HashSet<String>) {
        self.publish_gateways(incoming, |key, _| reset.contains(key));
    }

    fn publish_gateways(
        &self,
        incoming: HashMap<String, GatewayInput>,
        forget: impl Fn(&str, &HashMap<String, GatewayInput>) -> bool,
    ) {
        self.publish(|state| {
            let previous_count = state.gateways.len();
            state.gateways.retain(|key, _| !forget(key, &incoming));
            state.gateway_versions.retain(|key, _| state.gateways.contains_key(key));
            let retired = previous_count != state.gateways.len();
            if state.update_gateways(incoming) || retired {
                PublicationChange::InvalidateCache
            } else {
                PublicationChange::PreserveCache
            }
        });
    }

    pub fn replace_http_routes(&self, incoming: HashMap<String, RouteInput>, tables: HttpTables) {
        self.publish(|state| {
            state.routes.retain(|(kind, _), _| *kind != RouteKind::Http);
            state
                .routes
                .extend(incoming.into_iter().map(|(key, route)| ((RouteKind::Http, key), route)));
            state.http_tables = tables;
            PublicationChange::PreserveCache
        });
    }

    pub fn update_http_routes(
        &self,
        incoming: HashMap<String, RouteInput>,
        removed: &HashSet<String>,
        tables: HttpTables,
    ) {
        self.publish_edit(|state| {
            let mut delta = RouteDelta::default();
            for key in removed {
                if let Some(old) = state.routes.remove(&(RouteKind::Http, key.clone())) {
                    delta.removed.push(old);
                }
            }
            for (key, route) in incoming {
                let key = (RouteKind::Http, key);
                if let Some(old) = state.routes.insert(key, route.clone()) {
                    delta.removed.push(old);
                }
                delta.added.push(route);
            }
            state.http_tables = tables;
            (PublicationChange::PreserveCache, Some(delta))
        });
    }

    pub fn replace_grpc_routes(
        &self,
        incoming: HashMap<String, RouteInput>,
        tables: HashMap<ListenerKey, (Weak<GrpcPortRouteManager>, Arc<DomainGrpcRouteRules>)>,
    ) {
        self.change(|state| {
            state.routes.retain(|(kind, _), _| *kind != RouteKind::Grpc);
            state
                .routes
                .extend(incoming.into_iter().map(|(key, route)| ((RouteKind::Grpc, key), route)));
            state.grpc_tables = tables;
        });
    }

    pub fn update_grpc_routes(
        &self,
        incoming: HashMap<String, RouteInput>,
        removed: &HashSet<String>,
        tables: HashMap<ListenerKey, (Weak<GrpcPortRouteManager>, Arc<DomainGrpcRouteRules>)>,
    ) {
        self.change(|state| {
            state
                .routes
                .retain(|(kind, key), _| *kind != RouteKind::Grpc || !removed.contains(key));
            state
                .routes
                .extend(incoming.into_iter().map(|(key, route)| ((RouteKind::Grpc, key), route)));
            state.grpc_tables = tables;
        });
    }

    pub fn replace_stream_routes(&self, kind: RouteKind, incoming: HashMap<String, RouteInput>) {
        self.change(|state| {
            state.routes.retain(|(current_kind, _), _| *current_kind != kind);
            state
                .routes
                .extend(incoming.into_iter().map(|(key, route)| ((kind, key), route)));
        });
    }

    pub fn update_stream_routes(
        &self,
        kind: RouteKind,
        incoming: HashMap<String, RouteInput>,
        removed: &HashSet<String>,
    ) {
        self.change(|state| {
            state
                .routes
                .retain(|(current_kind, key), _| *current_kind != kind || !removed.contains(key));
            state
                .routes
                .extend(incoming.into_iter().map(|(key, route)| ((kind, key), route)));
        });
    }

    pub fn replace_http_plugins(&self, incoming: HashMap<String, Arc<EdgionPlugins>>) {
        self.publish(|state| {
            let removed = state
                .http_sources
                .keys()
                .filter(|key| !incoming.contains_key(*key))
                .cloned()
                .collect();
            let mut change = PublicationChange::from_plugin_edit(state.remove_http(&removed));
            for (key, source) in incoming {
                change = change.max(state.set_http(key, source, false));
            }
            change
        });
    }

    /// An add, including a same-key add, starts a fresh retention boundary.
    pub fn update_http_plugins(
        &self,
        added: HashMap<String, Arc<EdgionPlugins>>,
        updated: HashMap<String, Arc<EdgionPlugins>>,
        removed: &HashSet<String>,
    ) {
        self.publish(|state| {
            let mut change = PublicationChange::from_plugin_edit(state.remove_http(removed));
            for (key, source) in updated {
                change = change.max(state.set_http(key, source, false));
            }
            for (key, source) in added {
                change = change.max(state.set_http(key, source, true));
            }
            change
        });
    }

    pub fn replace_stream_plugins(&self, incoming: HashMap<String, Arc<EdgionStreamPlugins>>) {
        self.change(|state| {
            state.stream_sources.retain(|key, _| incoming.contains_key(key));
            state.stream_ids.retain(|key, _| incoming.contains_key(key));
            state.stream_generations.retain(|key, _| incoming.contains_key(key));
            state.set_stream(incoming);
        });
    }

    pub fn update_stream_plugins(
        &self,
        incoming: HashMap<String, Arc<EdgionStreamPlugins>>,
        removed: &HashSet<String>,
    ) {
        self.change(|state| {
            state.stream_sources.retain(|key, _| !removed.contains(key));
            state.stream_ids.retain(|key, _| !removed.contains(key));
            state.stream_generations.retain(|key, _| !removed.contains(key));
            state.set_stream(incoming);
        });
    }
}

impl Inputs {
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn remove_http(&mut self, removed: &HashSet<String>) -> bool {
        if removed.is_empty() {
            return false;
        }
        let previous_count = self.http_sources.len();
        self.http_sources.retain(|key, _| !removed.contains(key));
        self.http_latest.retain(|key, _| !removed.contains(key));
        for selected in self.selected.values_mut() {
            selected.retain(|_, selection| !removed.contains(&selection.raw_key));
        }
        previous_count != self.http_sources.len()
    }

    fn set_http(&mut self, key: String, source: Arc<EdgionPlugins>, fresh: bool) -> PublicationChange {
        if fresh {
            #[cfg(feature = "wasm")]
            self.artifact_resets.insert(key.clone());
            for selected in self.selected.values_mut() {
                selected.retain(|_, selection| selection.raw_key != key);
            }
        } else if let Some(old) = self
            .http_sources
            .get_mut(&key)
            .filter(|old| same_source_except_sync_version(old, &source))
        {
            if old.metadata.annotations == source.metadata.annotations {
                return PublicationChange::Unchanged;
            }
            *old = source;
            return PublicationChange::PreserveCache;
        }
        let id = self.id();
        let mut generation = PluginGeneration::from_source(&source);
        for (class, state) in &self.class_policies {
            if let Some(policy) = &state.policy {
                generation.set_class_policy(class, Some(policy));
            }
        }
        self.http_generations.insert(id, generation);
        self.http_latest.insert(key.clone(), id);
        self.http_sources.insert(key, source);
        PublicationChange::InvalidateCache
    }

    fn set_stream(&mut self, incoming: HashMap<String, Arc<EdgionStreamPlugins>>) {
        for (key, source) in incoming {
            if self
                .stream_sources
                .get(&key)
                .is_some_and(|old| same_source(old, &source))
            {
                continue;
            }
            let id = self.id();
            self.stream_ids.insert(key.clone(), id);
            self.stream_generations
                .insert(key.clone(), StreamPluginGeneration::new(Arc::clone(&source)));
            self.stream_sources.insert(key, source);
        }
    }

    fn update_gateways(&mut self, incoming: HashMap<String, GatewayInput>) -> bool {
        let mut invalidate_cache = false;
        for (key, gateway) in incoming {
            let previous = self.gateways.get(&key);
            invalidate_cache |= previous.is_none_or(|old| !gateway.same_response_cache_inputs(old));
            if previous.is_none_or(|old| old.listeners != gateway.listeners) {
                let id = self.id();
                self.gateway_versions.insert(key.clone(), id);
            }
            self.gateways.insert(key, gateway);
        }
        invalidate_cache
    }

    /// Class and EGC events own policy compilation. Re-evaluate plugin metadata for
    /// changed restrictions, including retained generations, without constructing entries.
    fn refresh_class_policies(&mut self) {
        let mut previous = std::mem::take(&mut self.class_policies);
        for (key, class) in &self.gateway_classes {
            let old = previous.remove(key);
            let (config, mut available) = match GatewayClassParametersRef::from_class(class) {
                Ok(None) => (None, true),
                Ok(Some(reference)) => {
                    let config = self.gateway_configs.get(reference.target().name()).cloned();
                    let available = config.is_some();
                    (config, available)
                }
                Err(_) => (None, false),
            };
            let policy = config
                .as_ref()
                .and_then(|c| c.spec.plugin_policy.as_ref())
                .and_then(|policy| {
                    if let Some(old) = old
                        .as_ref()
                        .filter(|old| old.config.as_ref().and_then(|c| c.spec.plugin_policy.as_ref()) == Some(policy))
                    {
                        available = old.available;
                        return old.policy.clone();
                    }
                    match policy.compile() {
                        Ok(compiled) => Some(Arc::new(compiled)),
                        Err(_) => {
                            available = false;
                            None
                        }
                    }
                });
            if old.as_ref().and_then(|old| old.policy.as_deref()) != policy.as_deref() {
                for plugin in self.http_generations.values_mut() {
                    plugin.set_class_policy(key, policy.as_deref());
                }
            }
            self.class_policies.insert(
                key.clone(),
                ClassPolicy {
                    config,
                    available,
                    policy,
                },
            );
        }
        for (key, removed) in previous {
            if removed.policy.is_some() {
                for plugin in self.http_generations.values_mut() {
                    plugin.set_class_policy(&key, None);
                }
            }
        }
    }

    fn scope_plan(&self, class: &str, gateways: &[(&String, &GatewayInput)], routes: &ClassRoutes) -> ScopePlan {
        static DEFAULT_POLICY: LazyLock<Arc<CompiledPluginPolicy>> = LazyLock::new(Arc::default);
        let settings = self.class_policies.get(class);
        let available = settings.is_some_and(|settings| settings.available);
        let config = settings.and_then(|settings| settings.config.clone());
        let policy = settings
            .and_then(|settings| settings.policy.clone())
            .unwrap_or_else(|| Arc::clone(&DEFAULT_POLICY));
        let globals: Vec<String> = config
            .as_ref()
            .map(|config| http_attachment_keys(HttpPluginAttachments::EgcGlobals(config)))
            .unwrap_or_default();
        let mut http: HashSet<String> = globals.iter().cloned().collect();
        let mut stream: HashMap<String, StreamStages> = HashMap::new();
        for (_, gateway) in gateways {
            http.extend(gateway.http_keys.iter().cloned());
            if let Some(key) = gateway.connection_key.as_ref().filter(|key| !key.is_empty()) {
                stream.entry(key.clone()).or_default().connection = true;
            }
        }
        http.extend(routes.http_refs.keys().cloned());
        for (key, stages) in &routes.stream {
            stream.entry(key.clone()).or_default().extend(*stages);
        }
        http.remove("");
        ScopePlan {
            signature: ScopeSignature {
                path_policy: config.as_ref().map(|c| c.spec.path_normalization).unwrap_or_default(),
                available,
                config: config.as_ref().map_or(0, |config| Arc::as_ptr(config) as usize),
                policy,
                globals,
                http: http
                    .into_iter()
                    .map(|key| {
                        let id = classify(&key, |raw_key| self.http_latest.get(raw_key).copied())
                            .unwrap_or(PluginTarget::Missing);
                        (key, id)
                    })
                    .collect(),
                stream: stream
                    .into_iter()
                    .map(|(key, stages)| {
                        let id = self.stream_ids.get(&key).copied();
                        (key, (id, stages))
                    })
                    .collect(),
            },
            config,
        }
    }

    fn compose(&mut self, previous: &PluginPublication, delta: Option<&RouteDelta>) -> PluginPublication {
        let mut classes: HashMap<&str, Vec<(&String, &GatewayInput)>> = HashMap::new();
        for (key, gateway) in &self.gateways {
            if !gateway.listeners.is_empty() {
                classes.entry(&gateway.class_name).or_default().push((key, gateway));
            }
        }
        let mut next = PluginPublication {
            cache_epoch: Default::default(),
            gateways: HashMap::new(),
            http_listeners: HashMap::new(),
            scopes: HashMap::new(),
            topology: if delta.is_some() {
                Arc::clone(&previous.topology)
            } else {
                Arc::new(self.compose_listener_topology(&previous.topology))
            },
            connections: Arc::clone(&previous.connections),
            http_sources: if delta.is_some() {
                Arc::clone(&previous.http_sources)
            } else {
                Arc::new(self.http_sources.clone())
            },
            stream_sources: if delta.is_some() {
                Arc::clone(&previous.stream_sources)
            } else {
                Arc::new(self.stream_sources.clone())
            },
            stats: PublicationStats::default(),
            inventory: Arc::clone(&previous.inventory),
        };
        let mut memberships = std::mem::take(&mut self.class_routes);
        memberships.retain(|class, _| classes.contains_key(class.as_str()));
        self.selected.retain(|class, _| classes.contains_key(class.as_str()));
        self.signatures.retain(|class, _| classes.contains_key(class.as_str()));
        let mut reuse_inventory = delta.is_some();
        for (class, gateways) in classes {
            let class = class.to_owned();
            let routes = memberships.entry(class.clone()).or_default();
            let contributes = |route: &RouteInput| route.contributes_to(&gateways, &next.topology.indices);
            let old_scope = previous.scopes.get(&class);
            let edits = routes.update(delta, &self.routes, contributes, old_scope);
            if let Some(previous_scope) = old_scope.filter(|_| edits.same_demand) {
                next.scopes
                    .insert(class, routes.reuse_scope(previous_scope, edits, &self.http_sources));
                continue;
            }
            let plan = self.scope_plan(&class, &gateways, routes);
            let old_signature = self.signatures.get(&class);
            let old_selected = self.selected.get(&class);
            let same_plugins = old_signature == Some(&plan.signature);
            reuse_inventory &= same_plugins;
            if let Some(previous_scope) = old_scope.filter(|_| same_plugins) {
                next.scopes
                    .insert(class, routes.reuse_scope(previous_scope, edits, &self.http_sources));
                continue;
            }
            let mut selection = HashMap::new();
            let mut scope = PluginScope {
                available: plan.signature.available,
                origin_trust: plan.config.as_deref().and_then(PluginScope::compile_origin_trust),
                config: plan.config,
                global_keys: plan.signature.globals.clone(),
                resolved_globals: None,
                has_access_log_extern: false,
                capture_csrf_origin: false,
                http: Arc::default(),
                stream: Arc::default(),
                rules: rpds::HashTrieMapSync::new_sync(),
            };
            if scope.available {
                // Request-only settings change the listener view, but not
                // literals compiled into an otherwise identical plugin.
                let same_policy = old_signature.is_some_and(|old| {
                    old.available
                        && old.policy == plan.signature.policy
                        && old.path_policy.literal_policy() == plan.signature.path_policy.literal_policy()
                });
                for (key, latest) in &plan.signature.http {
                    let (raw_key, latest) = match latest {
                        PluginTarget::Missing => continue,
                        PluginTarget::Ambiguous => {
                            Arc::make_mut(&mut scope.http)
                                .insert(key.clone(), Arc::new(CompiledPlugins::ambiguous_reference()));
                            continue;
                        }
                        PluginTarget::Unique { raw_key, source } => (raw_key, *source),
                    };
                    let prior = old_selected
                        .and_then(|selection| selection.get(key))
                        .filter(|selection| selection.raw_key == *raw_key);
                    if let Some(prior) = prior.filter(|prior| same_policy && prior.latest == latest) {
                        if let Some(view) = old_scope.and_then(|scope| scope.http.get(key)) {
                            Arc::make_mut(&mut scope.http).insert(key.clone(), Arc::clone(view));
                            selection.insert(key.clone(), prior.clone());
                            continue;
                        }
                    }
                    let (chosen, selected) = Selection::resolve(
                        &mut self.http_generations,
                        &class,
                        raw_key,
                        latest,
                        prior,
                        &plan.signature.path_policy,
                    );
                    selection.insert(key.clone(), selected);
                    Arc::make_mut(&mut scope.http).insert(key.clone(), chosen);
                }
                for (key, (_, stages)) in &plan.signature.stream {
                    if let Some(generation) = self.stream_generations.get_mut(key) {
                        let same = old_signature.is_some_and(|old| {
                            old.available
                                && old.policy == plan.signature.policy
                                && old.stream.get(key) == plan.signature.stream.get(key)
                        });
                        let old = old_scope.and_then(|scope| scope.stream.get(key));
                        let view = match old.filter(|_| same) {
                            Some(view) => Arc::clone(view),
                            None => generation.compile(&plan.signature.policy, *stages),
                        };
                        Arc::make_mut(&mut scope.stream).insert(key.clone(), view);
                    }
                }
                routes.publish_rules(&mut scope, old_scope, edits, &self.http_sources);
                scope.capture_csrf_origin = scope.http.values().any(|view| {
                    view.spec.spec.request_plugins.iter().flatten().any(|entry| {
                        entry.enable
                            && matches!(&entry.plugin, EdgionPlugin::Csrf(config) if config.origin_policy.is_some())
                    })
                });
                scope.has_access_log_extern = scope.http.values().any(|view| {
                    view.spec
                        .spec
                        .access_log_extern
                        .as_ref()
                        .is_some_and(|fields| !fields.is_empty())
                });
                scope.resolved_globals = scope.resolve_http_runtimes(&scope.global_keys);
            }
            next.scopes.insert(class.clone(), Arc::new(scope));
            self.selected.insert(class.clone(), selection);
            self.signatures.insert(class, plan.signature);
        }
        self.class_routes = memberships;
        self.compose_listeners(previous, &mut next, delta);
        let ai_route_tokens = next.scopes.values().map(|scope| scope.rules.size()).sum();
        if reuse_inventory {
            next.stats = PublicationStats {
                ai_route_tokens,
                ..previous.stats
            };
            return next;
        }
        self.release_unused_entries(delta.is_none());
        next.stats = PublicationStats {
            scopes: next.scopes.len(),
            http_generations: self.http_generations.len(),
            http_cached_entries: self
                .http_generations
                .values()
                .map(PluginGeneration::cached_entry_count)
                .sum(),
            stream_cached_entries: self
                .stream_generations
                .values()
                .map(StreamPluginGeneration::cached_entry_count)
                .sum(),
            ai_route_tokens,
            listeners: next.topology.listeners.len(),
        };
        let mut inventory = PublicationInventory::default();
        inventory.scopes.extend(next.scopes.keys().cloned());
        for (id, generation) in &self.http_generations {
            let source = generation.source();
            let key = format!(
                "{}/{}@{id}",
                source.metadata.namespace.as_deref().unwrap_or("default"),
                source.metadata.name.as_deref().unwrap_or("")
            );
            inventory.http_generations.push(key.clone());
            inventory.http_entries.extend(
                generation
                    .cached_entry_keys()
                    .map(|slot| format!("{key}/{:?}/{}", slot.stage, slot.index)),
            );
        }
        for (key, generation) in &self.stream_generations {
            let id = self.stream_ids[key];
            inventory.stream_entries.extend(
                generation
                    .cached_entry_keys()
                    .into_iter()
                    .map(|(tls, index)| format!("{key}@{id}/{}/{index}", if tls { "TlsRoute" } else { "Connection" })),
            );
        }
        inventory.scopes.sort();
        inventory.http_generations.sort();
        inventory.http_entries.sort();
        inventory.stream_entries.sort();
        next.inventory = Arc::new(inventory);
        next
    }

    fn release_unused_entries(&mut self, stream_inputs_may_have_changed: bool) {
        let mut http_demand: HashMap<u64, EntryDemand> = HashMap::new();
        let mut stream_demand: HashMap<String, StreamEntryDemand> = HashMap::new();
        for (class, selection) in &self.selected {
            let signature = &self.signatures[class];
            for choice in selection.values() {
                http_demand
                    .entry(choice.executable)
                    .or_default()
                    .extend(choice.permitted.iter().copied());
            }
            if stream_inputs_may_have_changed && signature.available {
                for (key, (_, stages)) in &signature.stream {
                    if let Some(generation) = self.stream_generations.get(key) {
                        stream_demand
                            .entry(key.clone())
                            .or_default()
                            .extend(&generation.demand(&signature.policy, *stages));
                    }
                }
            }
        }
        let current: HashSet<u64> = self.http_latest.values().copied().collect();
        self.http_generations.retain(|id, generation| {
            generation.release_unneeded_entries(http_demand.get(id).unwrap_or(&EntryDemand::new()));
            current.contains(id) || http_demand.contains_key(id)
        });
        if !stream_inputs_may_have_changed {
            return;
        }
        for (key, generation) in &mut self.stream_generations {
            generation.release_unneeded_entries(stream_demand.get(key).unwrap_or(&StreamEntryDemand::default()));
        }
    }

    fn compose_listener_topology(&self, previous: &ListenerTopology) -> ListenerTopology {
        let mut topology = ListenerTopology::default();
        let mut entries: HashMap<ListenerKey, Vec<(String, ListenerEntry)>> = HashMap::new();
        let mut incompatible = HashSet::new();
        for (key, gateway) in &self.gateways {
            // A class update can arrive independently of its Gateway. Compare
            // declared targets even when the named config is temporarily absent.
            let target = self
                .gateway_classes
                .get(&gateway.class_name)
                .and_then(|class| GatewayClassParametersRef::from_class(class).ok())
                .map(|reference| reference.map(|r| r.target().name()));
            for listener in &gateway.listeners {
                if let (Some(bound), Some(target)) = (self.listener_configs.get(&listener.key), target) {
                    if bound.as_deref() != target {
                        incompatible.insert(listener.key.clone());
                        continue;
                    }
                }
                topology
                    .listeners
                    .entry(listener.key.clone())
                    .or_default()
                    .push(key.clone());
                topology
                    .index_signatures
                    .entry(listener.key.clone())
                    .or_default()
                    .push((key.clone(), self.gateway_versions.get(key).copied().unwrap_or_default()));
                entries
                    .entry(listener.key.clone())
                    .or_default()
                    .push((key.clone(), listener.entry.clone()));
            }
        }
        // Withhold the entire key so removing an exact host cannot redirect it
        // to a wildcard peer. Restoring the original target republishes the key.
        for key in incompatible {
            topology.listeners.remove(&key);
            topology.index_signatures.remove(&key);
        }
        for keys in topology.listeners.values_mut() {
            keys.sort();
            keys.dedup();
        }
        for (key, signature) in &mut topology.index_signatures {
            signature.sort();
            let old = previous
                .indices
                .get(key)
                .filter(|_| previous.index_signatures.get(key) == Some(signature));
            let index = match old {
                Some(old) => Arc::clone(old),
                None => Arc::new(GatewayInfoIndex::from_entries(
                    Some(key.clone()),
                    entries.remove(key).unwrap_or_default(),
                )),
            };
            topology.indices.insert(key.clone(), index);
        }
        topology
    }

    fn compose_listeners(
        &mut self,
        previous: &PluginPublication,
        next: &mut PluginPublication,
        delta: Option<&RouteDelta>,
    ) {
        for (key, gateway) in &self.gateways {
            let Some(scope) = next.scopes.get(&gateway.class_name) else {
                continue;
            };
            let gateway_scope = match previous
                .gateways
                .get(key)
                .filter(|old| Arc::ptr_eq(&old.scope, scope) && old.http_keys == gateway.http_keys)
            {
                Some(old) => Arc::clone(old),
                None => Arc::new(GatewayScope {
                    gateway_key: key.clone(),
                    scope: Arc::clone(scope),
                    http_keys: gateway.http_keys.clone(),
                    resolved_http: scope.resolve_http_runtimes(&gateway.http_keys),
                }),
            };
            next.gateways.insert(key.clone(), gateway_scope);
        }
        let empty = HttpListenerPublication::empty();
        // Project only directly granted public rules onto their serving listeners.
        // Delegation children contribute plugin demand to every GatewayClass, but
        // that demand alone cannot authorize cache nomination.
        let owners = &mut self.public_owners;
        if let Some(delta) = delta {
            for old in &delta.removed {
                update_public_owners(owners, old, previous, false);
            }
            for new in &delta.added {
                update_public_owners(owners, new, next, true);
            }
        } else {
            owners.clear();
            for route in self.routes.values() {
                update_public_owners(owners, route, next, true);
            }
        }
        for (listener, keys) in &next.topology.listeners {
            let (http_manager, http) = self
                .http_tables
                .get(listener)
                .map(|pair| (&pair.0, &pair.1))
                .unwrap_or((&empty.http_manager, &empty.http));
            let (grpc_manager, grpc) = self
                .grpc_tables
                .get(listener)
                .map(|pair| (&pair.0, &pair.1))
                .unwrap_or((&empty.grpc_manager, &empty.grpc));
            let index = next.topology.indices.get(listener).expect("listener has an index");
            // Routing consumes the path before a logical Gateway has been selected.
            // All owners of a shared listener must agree on one path space.
            let mut policies = keys.iter().map(|key| {
                next.gateways[key]
                    .scope
                    .config
                    .as_ref()
                    .map(|c| c.spec.path_normalization)
                    .unwrap_or_default()
            });
            let first = policies.next().unwrap_or_default();
            let path_policy = policies.all(|value| value == first).then_some(first);
            let prior = previous.http_listeners.get(listener);
            let old = prior.filter(|old| {
                old.path_policy == path_policy
                    && old.http_manager.ptr_eq(http_manager)
                    && old.grpc_manager.ptr_eq(grpc_manager)
                    && std::ptr::eq(old.http_source.as_ptr(), Arc::as_ptr(http))
                    && Arc::ptr_eq(&old.grpc, grpc)
                    && Arc::ptr_eq(&old.index, index)
                    && old.has_public_get_route == owners.contains_key(listener)
                    && old.gateway_count() == keys.len()
                    && keys.iter().all(|key| {
                        old.select_gateway(key).is_some_and(|view| {
                            view.has_public_get_route
                                == owners.get(listener).is_some_and(|counts| counts.contains_key(key))
                        }) && old
                            .gateway(key)
                            .zip(next.gateways.get(key))
                            .is_some_and(|(a, b)| Arc::ptr_eq(&a, b))
                    })
            });
            let view = old.cloned().unwrap_or_else(|| {
                let bound = match path_policy {
                    Some(cfg) => {
                        let reusable = prior.filter(|p| {
                            p.http_manager.ptr_eq(http_manager)
                                && p.path_policy
                                    .is_some_and(|old| old.literal_policy() == cfg.literal_policy())
                        });
                        crate::routes::http::routes_mgr::bind_path_policy(http, &cfg, reusable.map(|p| &p.http))
                    }
                    None => Arc::clone(&empty.http),
                };
                HttpListenerPublication::new(
                    (http_manager.clone(), bound),
                    Arc::downgrade(http),
                    path_policy,
                    (grpc_manager.clone(), Arc::clone(grpc)),
                    Arc::clone(index),
                    keys.iter()
                        .filter_map(|key| next.gateways.get(key).map(|view| (key.clone(), Arc::clone(view))))
                        .collect(),
                    owners.get(listener),
                )
            });
            next.http_listeners.insert(listener.clone(), view);
        }
        // HTTPRoute deltas change neither listener ownership nor Stream connection policy.
        if delta.is_none() {
            next.connections = Arc::new(
                next.topology
                    .listeners
                    .iter()
                    .map(|(listener, keys)| (listener.clone(), self.connection_view(keys, next)))
                    .collect(),
            );
        }
    }

    fn connection_view(&self, keys: &[String], publication: &PluginPublication) -> ConnectionView {
        #[cfg(test)]
        super::tests::record_connection_view();
        if keys.iter().all(|key| self.gateways[key].connection_key.is_none()) {
            return ConnectionView::Empty;
        }
        let mut common = None;
        let mut signature = None;
        for key in keys {
            let gateway = &self.gateways[key];
            let scope = &publication.gateways[key].scope;
            if !scope.available {
                return ConnectionView::Unavailable;
            }
            let mut current = Vec::new();
            if let Some(resource_key) = &gateway.connection_key {
                if resource_key.is_empty() {
                    return ConnectionView::Unavailable;
                }
                let Some(source) = self.stream_sources.get(resource_key) else {
                    return ConnectionView::Unavailable;
                };
                let Some(view) = scope.stream.get(resource_key) else {
                    return ConnectionView::Unavailable;
                };
                let policy = &self.signatures[&gateway.class_name].policy;
                for (index, entry) in source
                    .spec
                    .plugins
                    .iter()
                    .flatten()
                    .enumerate()
                    .filter(|(_, entry)| entry.is_enabled())
                {
                    let action = policy.action_for(PluginFamily::Stream, entry.type_name());
                    if action != Some(PluginPolicyAction::Bypass) {
                        current.push((resource_key.as_str(), self.stream_ids[resource_key], index, action));
                    }
                }
                if !current.is_empty() {
                    common = Some(Arc::clone(view));
                }
            }
            match &signature {
                Some(previous) if previous != &current => return ConnectionView::Unavailable,
                None => signature = Some(current),
                _ => {}
            }
        }
        common.map_or(ConnectionView::Empty, ConnectionView::Ready)
    }
}

fn rule_admission(
    route: &Arc<HTTPRoute>,
    scope: &PluginScope,
    sources: &HashMap<String, Arc<EdgionPlugins>>,
) -> RuleAdmission {
    let namespace = route.metadata.namespace.as_deref().unwrap_or("default");
    let inventory_key = format!("{namespace}/{}", route.metadata.name.as_deref().unwrap_or(""));
    let count = route.spec.rules.as_ref().map_or(0, |rules| rules.len());
    let mut access = vec![RuleAccess::default(); count];
    let mut public_get = false;
    let Ok(references) = HttpRouteExtensionRefs::from_route(route) else {
        return RuleAdmission {
            source: Arc::downgrade(route),
            inventory_key,
            access,
            public_get,
        };
    };
    for (index, rule) in effective_http_rules(route) {
        let delegating = rule
            .backend_refs
            .iter()
            .flatten()
            .any(edgion_resources::HTTPBackendRef::is_route_delegation_ref);
        let mut graphql_plugins = Vec::new();
        let mut graphql_sources = Vec::new();
        let mut active_count = 0;
        let mut configs = Vec::new();
        let mut missing = None;
        for key in rule
            .filters
            .iter()
            .flatten()
            .enumerate()
            .filter_map(|(filter, _)| references.effective_at(index, None, filter))
            .filter_map(extension_ref_key)
        {
            if let Ok(PluginTarget::Unique { source, .. }) = classify(&key, |raw| sources.get(raw).cloned()) {
                graphql_sources.push(source);
            }
            match scope.http.get(&key) {
                Some(view) => {
                    graphql_plugins.push(view.spec.as_ref());
                    for entry in view
                        .spec
                        .spec
                        .request_plugins
                        .iter()
                        .flatten()
                        .filter(|entry| entry.is_enabled())
                    {
                        match &entry.plugin {
                            EdgionPlugin::AiProxy(config) => {
                                active_count += 1;
                                configs.push(config);
                            }
                            EdgionPlugin::ResponseCache(config) => public_get |= config.share_public_get && !delegating,
                            _ => {}
                        }
                    }
                }
                None => missing = Some(key),
            }
        }
        access[index].graphql = edgion_resources::plugin_configs::graphql_router_rule_binding_error(
            rule,
            namespace,
            &graphql_sources.iter().map(|source| source.as_ref()).collect::<Vec<_>>(),
            delegating,
        )
        .is_none()
            && edgion_resources::plugin_configs::graphql_router_rule_error(
                rule,
                namespace,
                &graphql_plugins,
                delegating,
            )
            .is_none();
        access[index].ai = ai_rule_invalid_reason(
            rule,
            namespace,
            rule.resolved_ai_admission.as_ref(),
            AiProxyAdmission {
                active_count,
                configs: &configs,
                missing_reference: missing.as_deref(),
            },
        )
        .is_none();
    }
    RuleAdmission {
        source: Arc::downgrade(route),
        inventory_key,
        access,
        public_get,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/publication/publisher_test/response_cache_epoch_tests.rs"]
mod response_cache_epoch_tests;
