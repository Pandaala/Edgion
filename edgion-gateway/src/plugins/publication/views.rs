//! Immutable, request-readable output of one complete publication transaction.

use crate::routes::grpc::{DomainGrpcRouteRules, GrpcPortRouteManager};
use crate::routes::http::routes_mgr::{DomainRouteRules, HttpPortRouteManager};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Weak};

use edgion_resources::resources::edgion_plugins::AccessLogExternField;
use edgion_resources::{EdgionGatewayConfig, EdgionPlugins, EdgionStreamPlugins, HTTPRoute, ListenerKey};

use crate::plugins::http::CompiledPlugins;
use crate::plugins::runtime::conditions::ip_refs::{BoundIpPredicate, IpConditionCompiler};
use crate::plugins::runtime::PluginRuntime;
use crate::plugins::stream::CompiledStreamPlugins;
use crate::runtime::store::listener_gateway_info::GatewayInfoIndex;

/// One listener's routing and policy generation, retained before early plugins.
/// Tables and scopes retain no publisher or manager ownership. Weak manager
/// identities preserve each physical listener handle's reachability boundary.
pub(crate) struct HttpListenerPublication {
    /// None means incompatible path policies on a shared physical service.
    pub(crate) path_policy: Option<edgion_resources::path_normalization::PathNormalizationConfig>,
    pub(super) http_source: Weak<DomainRouteRules>,
    pub(super) http: Arc<DomainRouteRules>,
    pub(super) grpc: Arc<DomainGrpcRouteRules>,
    pub(super) http_manager: Weak<HttpPortRouteManager>,
    pub(super) grpc_manager: Weak<GrpcPortRouteManager>,
    pub index: Arc<GatewayInfoIndex>,
    owners: ListenerOwners,
    /// Cold hint for raw ingress inspection before logical Gateway selection.
    pub(crate) has_public_get_route: bool,
    pub(crate) capture_csrf_origin: bool,
    pub(crate) cache_epoch: crate::response_cache::PublicationEpoch,
}

enum ListenerOwners {
    Empty,
    Unique(Arc<GatewayScope>),
    // Children always have Unique owners and no link to this map or siblings.
    Shared(HashMap<String, Arc<HttpListenerPublication>>),
}

impl HttpListenerPublication {
    pub fn empty() -> Arc<Self> {
        static EMPTY: LazyLock<Arc<HttpListenerPublication>> = LazyLock::new(|| {
            Arc::new(HttpListenerPublication {
                http_source: Weak::new(),
                path_policy: Some(Default::default()),
                http_manager: Weak::new(),
                grpc_manager: Weak::new(),
                http: Arc::new(DomainRouteRules::new()),
                grpc: Arc::new(DomainGrpcRouteRules::new()),
                index: Arc::new(GatewayInfoIndex::from_entries(None, Vec::new())),
                owners: ListenerOwners::Empty,
                has_public_get_route: false,
                capture_csrf_origin: false,
                cache_epoch: crate::response_cache::PublicationEpoch::default(),
            })
        });
        Arc::clone(&EMPTY)
    }

    /// Cold construction; shared listeners have exactly one level of owner views.
    pub(super) fn new(
        (http_manager, http): (Weak<HttpPortRouteManager>, Arc<DomainRouteRules>),
        http_source: Weak<DomainRouteRules>,
        path_policy: Option<edgion_resources::path_normalization::PathNormalizationConfig>,
        (grpc_manager, grpc): (Weak<GrpcPortRouteManager>, Arc<DomainGrpcRouteRules>),
        index: Arc<GatewayInfoIndex>,
        gateways: HashMap<String, Arc<GatewayScope>>,
        public_get_owners: Option<&HashMap<String, usize>>,
    ) -> Arc<Self> {
        let has_public_get_route = public_get_owners.is_some();
        let capture_csrf_origin = gateways.values().any(|owner| owner.scope.capture_csrf_origin);
        let owners = match gateways.len() {
            0 => ListenerOwners::Empty,
            1 => ListenerOwners::Unique(gateways.into_values().next().expect("one gateway")),
            _ => ListenerOwners::Shared(
                gateways
                    .into_iter()
                    .map(|(key, scope)| {
                        let child = Arc::new(Self {
                            http_source: http_source.clone(),
                            path_policy,
                            http_manager: http_manager.clone(),
                            grpc_manager: grpc_manager.clone(),
                            http: Arc::clone(&http),
                            grpc: Arc::clone(&grpc),
                            index: Arc::clone(&index),
                            has_public_get_route: public_get_owners
                                .is_some_and(|owners| owners.contains_key(key.as_str())),
                            owners: ListenerOwners::Unique(scope),
                            capture_csrf_origin,
                            cache_epoch: crate::response_cache::PublicationEpoch::default(),
                        });
                        (key, child)
                    })
                    .collect(),
            ),
        };
        Arc::new(Self {
            http_source,
            path_policy,
            http_manager,
            grpc_manager,
            http,
            grpc,
            index,
            owners,
            has_public_get_route,
            capture_csrf_origin,
            cache_epoch: crate::response_cache::PublicationEpoch::default(),
        })
    }

    /// Cold publication stamping shares routing and scope allocations. Children
    /// receive the same complete token before the new snapshot becomes visible.
    fn with_cache_epoch(&self, epoch: &crate::response_cache::PublicationEpoch) -> Arc<Self> {
        let owners = match &self.owners {
            ListenerOwners::Empty => ListenerOwners::Empty,
            ListenerOwners::Unique(scope) => ListenerOwners::Unique(Arc::clone(scope)),
            ListenerOwners::Shared(children) => ListenerOwners::Shared(
                children
                    .iter()
                    .map(|(key, child)| (key.clone(), child.with_cache_epoch(epoch)))
                    .collect(),
            ),
        };
        Arc::new(Self {
            http: Arc::clone(&self.http),
            grpc: Arc::clone(&self.grpc),
            http_source: self.http_source.clone(),
            path_policy: self.path_policy,
            http_manager: self.http_manager.clone(),
            grpc_manager: self.grpc_manager.clone(),
            index: Arc::clone(&self.index),
            owners,
            has_public_get_route: self.has_public_get_route,
            capture_csrf_origin: self.capture_csrf_origin,
            cache_epoch: epoch.clone(),
        })
    }

    /// Compare stable manager identity, never the manager's mutable table.
    pub fn http_routes(&self, manager: &Arc<HttpPortRouteManager>) -> Arc<DomainRouteRules> {
        if std::ptr::eq(self.http_manager.as_ptr(), Arc::as_ptr(manager)) {
            Arc::clone(&self.http)
        } else {
            Arc::clone(&Self::empty().http)
        }
    }

    pub fn grpc_routes(&self, manager: &Arc<GrpcPortRouteManager>) -> Arc<DomainGrpcRouteRules> {
        if std::ptr::eq(self.grpc_manager.as_ptr(), Arc::as_ptr(manager)) {
            Arc::clone(&self.grpc)
        } else {
            Arc::clone(&Self::empty().grpc)
        }
    }

    pub fn gateway(&self, key: &str) -> Option<Arc<GatewayScope>> {
        match &self.owners {
            ListenerOwners::Empty => None,
            ListenerOwners::Unique(scope) => (scope.gateway_key == key).then(|| Arc::clone(scope)),
            ListenerOwners::Shared(owners) => owners.get(key).and_then(|view| view.unique_gateway()).cloned(),
        }
    }

    pub fn unique_gateway(&self) -> Option<&Arc<GatewayScope>> {
        match &self.owners {
            ListenerOwners::Unique(scope) => Some(scope),
            _ => None,
        }
    }

    pub(super) fn gateway_count(&self) -> usize {
        match &self.owners {
            ListenerOwners::Empty => 0,
            ListenerOwners::Unique(_) => 1,
            ListenerOwners::Shared(owners) => owners.len(),
        }
    }

    pub fn select_gateway(self: &Arc<Self>, key: &str) -> Option<Arc<Self>> {
        match &self.owners {
            ListenerOwners::Empty => None,
            ListenerOwners::Unique(scope) => (scope.gateway_key == key).then(|| Arc::clone(self)),
            ListenerOwners::Shared(owners) => owners.get(key).cloned(),
        }
    }
}

pub(crate) struct GatewayScope {
    pub gateway_key: String,
    pub scope: Arc<PluginScope>,
    pub http_keys: Vec<String>,
    /// `http_keys` resolved against `scope` once at publication; `None` when
    /// there are no keys or the scope is unavailable; a missing target
    /// is kept as a fail-closed placeholder.
    pub resolved_http: Option<Arc<[Arc<PluginRuntime>]>>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RuleAccess {
    pub ai: bool,
    pub graphql: bool,
}

impl RuleAccess {
    pub fn allowed(self) -> bool {
        self.ai && self.graphql
    }
}

pub(crate) struct RuleAdmission {
    pub source: Weak<HTTPRoute>,
    pub(super) inventory_key: String,
    pub(super) access: Vec<RuleAccess>,
    pub(super) public_get: bool,
}

#[derive(Clone)]
pub(crate) struct PluginScope {
    pub available: bool,
    pub config: Option<Arc<EdgionGatewayConfig>>,
    /// Authorized by the matched GatewayClass, even on a shared socket.
    pub origin_trust: Option<Arc<BoundIpPredicate>>,
    pub global_keys: Vec<String>,
    /// `global_keys` resolved against `http` once at publication; `None` when
    /// there are no keys or the scope is unavailable; a missing target
    /// is kept as a fail-closed placeholder.
    pub resolved_globals: Option<Arc<[Arc<PluginRuntime>]>>,
    pub has_access_log_extern: bool,
    pub(super) capture_csrf_origin: bool,
    pub(super) http: Arc<HashMap<String, Arc<CompiledPlugins>>>,
    pub(super) stream: Arc<HashMap<String, Arc<CompiledStreamPlugins>>>,
    pub(super) rules: rpds::HashTrieMapSync<usize, RuleAdmission>,
}

impl PluginScope {
    pub(crate) fn compile_origin_trust(config: &EdgionGatewayConfig) -> Option<Arc<BoundIpPredicate>> {
        let refs = config.spec.forwarded_headers.trusted.as_ref()?;
        if !config.spec.validate_origin_trust().is_empty() {
            return None;
        }
        IpConditionCompiler::from_gateway_trust(config, refs).ok()?.bind(refs)
    }

    /// Retain the runtime directly without a temporary compiled-resource owner.
    pub fn http_runtime(&self, key: &str) -> Option<Arc<PluginRuntime>> {
        self.http.get(key).map(|compiled| Arc::clone(&compiled.plugin_runtime))
    }

    /// Cold-path resolution of ordered plugin keys for one publication. Keeps
    /// order, duplicates and ambiguous-reference runtimes; a key with no target
    /// becomes a fail-closed missing-reference runtime (500), never a silent
    /// drop. An unavailable scope prepares nothing because requests answer 503
    /// before these slices are installed. Dangling keys are not logged by design; see
    /// `skills/04-review/observability/mandatory-design/global-plugins-resolve-no-tracing.md`.
    pub(super) fn resolve_http_runtimes(&self, keys: &[String]) -> Option<Arc<[Arc<PluginRuntime>]>> {
        if !self.available {
            return None;
        }
        let mut missing: Option<Arc<PluginRuntime>> = None;
        let runtimes: Vec<_> = keys
            .iter()
            .map(|key| {
                self.http_runtime(key).unwrap_or_else(|| {
                    Arc::clone(missing.get_or_insert_with(|| Arc::new(PluginRuntime::missing_reference())))
                })
            })
            .collect();
        (!runtimes.is_empty()).then(|| Arc::from(runtimes))
    }

    /// Borrow log declarations from this captured generation.
    pub fn http_log_fields(&self, key: &str) -> &[AccessLogExternField] {
        self.http
            .get(key)
            .map(|compiled| compiled.spec.access_log_extern_fields())
            .unwrap_or_default()
    }

    pub fn stream(&self, key: &str) -> Option<Arc<CompiledStreamPlugins>> {
        self.stream.get(key).cloned()
    }

    /// The Weak token prevents allocation reuse without retaining the route.
    /// A route table from another publication must never borrow this decision.
    pub fn rule_access(&self, route: &Arc<HTTPRoute>, index: usize) -> RuleAccess {
        if !self.available {
            return RuleAccess::default();
        }
        self.rules
            .get(&(Arc::as_ptr(route) as usize))
            .filter(|gate| std::ptr::eq(gate.source.as_ptr(), Arc::as_ptr(route)))
            .and_then(|gate| gate.access.get(index))
            .copied()
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub(crate) enum ConnectionView {
    Empty,
    Unavailable,
    Ready(Arc<CompiledStreamPlugins>),
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(crate) struct PublicationStats {
    pub scopes: usize,
    pub http_generations: usize,
    pub http_cached_entries: usize,
    pub stream_cached_entries: usize,
    pub ai_route_tokens: usize,
    pub listeners: usize,
}

#[derive(Clone, Default, serde::Serialize)]
pub(crate) struct PublicationInventory {
    pub scopes: Vec<String>,
    pub http_generations: Vec<String>,
    pub http_entries: Vec<String>,
    pub stream_entries: Vec<String>,
    pub ai_routes: Vec<String>,
}

/// Listener ownership and indices shared by HTTPRoute delta publications.
#[derive(Default)]
pub(super) struct ListenerTopology {
    pub(super) listeners: HashMap<ListenerKey, Vec<String>>,
    pub(super) indices: HashMap<ListenerKey, Arc<GatewayInfoIndex>>,
    pub(super) index_signatures: HashMap<ListenerKey, Vec<(String, u64)>>,
}

#[derive(Default)]
pub(crate) struct PluginPublication {
    pub(crate) cache_epoch: crate::response_cache::PublicationEpoch,
    pub(super) gateways: HashMap<String, Arc<GatewayScope>>,
    pub(super) http_listeners: HashMap<ListenerKey, Arc<HttpListenerPublication>>,
    pub(super) scopes: HashMap<String, Arc<PluginScope>>,
    pub(super) topology: Arc<ListenerTopology>,
    pub(super) connections: Arc<HashMap<ListenerKey, ConnectionView>>,
    pub(super) http_sources: Arc<HashMap<String, Arc<EdgionPlugins>>>,
    pub(super) stream_sources: Arc<HashMap<String, Arc<EdgionStreamPlugins>>>,
    pub(super) stats: PublicationStats,
    pub(super) inventory: Arc<PublicationInventory>,
}

impl PluginPublication {
    #[cfg(feature = "wasm")]
    pub(crate) fn wasm_views(
        &self,
        key: &str,
        snap: &crate::plugins::runtime::edgion_config_data::EdgionConfigDataSnapshot,
    ) -> Vec<crate::plugins::http::wasm::vm_manager::artifacts::Observation> {
        let mut views = Vec::new();
        for (class, scope) in &self.scopes {
            if !scope.available {
                continue;
            }
            for view in scope.http.values().filter(|v| {
                v.has_executable_wasm_view()
                    && Some((v.spec.namespace().unwrap_or("default"), v.spec.name())) == key.split_once('/')
            }) {
                views.extend(
                    view.plugin_runtime
                        .deployments
                        .iter()
                        .map(|d| d.observation(class, snap)),
                );
            }
        }
        views.sort_by(|a, b| a.view.cmp(&b.view));
        views
    }

    #[cfg(feature = "wasm")]
    pub(super) fn deployments(&self) -> Vec<Arc<crate::plugins::http::wasm::vm_manager::artifacts::Deployment>> {
        #[cfg(test)]
        super::tests::record_deployment_scan();
        let mut seen = std::collections::HashSet::new();
        self.scopes
            .values()
            .filter(|s| s.available)
            .flat_map(|s| s.http.values())
            .filter(|v| v.has_executable_wasm_view())
            .flat_map(|v| v.plugin_runtime.deployments.iter())
            .filter(|v| seen.insert(Arc::as_ptr(v)))
            .cloned()
            .collect()
    }
    pub(super) fn stamp_cache_epoch(&mut self, epoch: crate::response_cache::PublicationEpoch) {
        if epoch.id == 0 && !epoch.is_initialized() {
            return;
        }
        for view in self.http_listeners.values_mut() {
            if epoch.id == 0 || view.cache_epoch.id != epoch.id {
                *view = view.with_cache_epoch(&epoch);
            }
        }
        self.cache_epoch = epoch;
    }

    pub fn http_listener(&self, key: &ListenerKey) -> Arc<HttpListenerPublication> {
        self.http_listeners
            .get(key)
            .cloned()
            .unwrap_or_else(HttpListenerPublication::empty)
    }

    pub fn gateway(&self, key: &str) -> Option<Arc<GatewayScope>> {
        self.gateways.get(key).cloned()
    }

    pub fn connection(&self, key: &ListenerKey) -> ConnectionView {
        self.connections
            .get(key)
            .cloned()
            .unwrap_or(ConnectionView::Unavailable)
    }

    pub fn listener_index(&self, key: &ListenerKey) -> Option<&Arc<GatewayInfoIndex>> {
        self.topology.indices.get(key)
    }

    pub fn http_sources(&self) -> &HashMap<String, Arc<EdgionPlugins>> {
        &self.http_sources
    }

    pub fn stream_sources(&self) -> &HashMap<String, Arc<EdgionStreamPlugins>> {
        &self.stream_sources
    }

    /// Configuration-only capability lookup. Requests use their captured scope.
    pub fn any_http(&self, key: &str, predicate: impl Fn(&CompiledPlugins) -> bool) -> bool {
        self.scopes
            .values()
            .filter(|scope| scope.available)
            .filter_map(|scope| scope.http.get(key))
            .any(|view| predicate(view))
    }

    pub fn stats(&self) -> PublicationStats {
        self.stats
    }

    /// Sorted debug identities for the existing cache-residue inspection path.
    pub fn inventory(&self) -> PublicationInventory {
        let mut inventory = self.inventory.as_ref().clone();
        for (class, scope) in &self.scopes {
            for gate in scope.rules.values() {
                inventory.ai_routes.push(format!("{class}/{}", gate.inventory_key));
            }
        }
        inventory.ai_routes.sort();
        inventory
    }
}
