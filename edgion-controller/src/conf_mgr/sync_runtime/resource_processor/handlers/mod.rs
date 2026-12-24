//! Resource Handlers
//!
//! This module contains ProcessorHandler implementations for each resource type.
//! Handlers are stateless and only define processing logic - state management
//! is handled by ResourceProcessor.

pub mod auth_spec;
mod backend_capability;
mod backend_tls_policy;
pub(crate) mod config_data_ref_mark;
mod configmap;
pub(crate) mod dns_resolver_guard;
mod edgion_acme;
mod edgion_backend;
mod edgion_backend_traffic_policy;
mod edgion_config_data;
mod edgion_gateway_config;
mod edgion_plugins;
mod edgion_stream_plugins;
mod edgion_tls;
mod endpoint_slice;
mod gateway;
mod gateway_class;
#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/mod_test/gateway_ownership_tests.rs"]
mod gateway_ownership_tests;
mod grpc_route;
pub(crate) mod grpc_route_delegation;
pub(crate) mod hostname_resolution;
mod http_route;
mod ip_list_refs;
mod link_sys;
mod link_sys_refs;
mod plugins;
mod reference_grant;
mod request_mirror;
mod route_auth;
mod route_backend_refs;
pub(crate) mod route_delegation;
mod route_terminal;
pub(crate) mod route_utils;
pub(crate) mod san_guard;
mod secret;
mod service;
mod tcp_route;
mod tls_route;
mod udp_route;

pub use backend_tls_policy::BackendTlsPolicyHandler;
pub use configmap::ConfigMapHandler;
pub use edgion_acme::EdgionAcmeHandler;
pub use edgion_backend::EdgionBackendHandler;
pub use edgion_backend_traffic_policy::EdgionBackendTrafficPolicyHandler;
pub use edgion_config_data::EdgionConfigDataHandler;
pub use edgion_gateway_config::EdgionGatewayConfigHandler;
pub use edgion_plugins::EdgionPluginsHandler;
pub use edgion_stream_plugins::EdgionStreamPluginsHandler;
pub use edgion_tls::EdgionTlsHandler;
pub use endpoint_slice::EndpointSliceHandler;
pub use gateway::GatewayHandler;
pub use gateway_class::{GatewayClassHandler, GatewayClassOwnership};
pub use grpc_route::GrpcRouteHandler;
pub use http_route::HttpRouteHandler;
pub use link_sys::LinkSysHandler;
pub use reference_grant::ReferenceGrantHandler;
pub use secret::SecretHandler;
pub use service::ServiceHandler;
pub use tcp_route::TcpRouteHandler;
pub use tls_route::TlsRouteHandler;
pub use udp_route::UdpRouteHandler;

use crate::conf_mgr::sync_runtime::resource_processor::{HandlerContext, ResourceRef};
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::resources::common::ParentReference;
use edgion_resources::resources::edgion_backend_traffic_policy::{PolicyTargetKey, PolicyTargetKind};
use edgion_resources::ResourceKind;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Gateway index identity for one Gateway API Route. The raw workqueue key
/// can be bare, but listener attachment uses the effective namespace.
struct RouteAttachment<'a> {
    kind: ResourceKind,
    namespace: &'a str,
    key: String,
}

impl<'a> RouteAttachment<'a> {
    fn of<K: kube::Resource + edgion_resources::ResourceMeta>(route: &'a K) -> Self {
        let meta = route.meta();
        let namespace = meta.namespace.as_deref().unwrap_or("default");
        Self {
            kind: K::resource_kind(),
            namespace,
            key: format!("{namespace}/{}", meta.name.as_deref().unwrap_or("")),
        }
    }

    /// Subscribe before the first Gateway read without losing old parents.
    fn subscribe(&self, parents: &[ParentReference], ctx: &HandlerContext) {
        ctx.runtime()
            .gateway_route_index
            .register_route_dependencies(self.kind, &self.key, parents, self.namespace);
    }

    /// Replace parents only after status has refreshed accepted listener counts.
    async fn finish(&self, parents: Option<&[ParentReference]>, ctx: &HandlerContext) {
        let dropped = ctx.runtime().gateway_route_index.update_route(
            self.kind,
            &self.key,
            parents.unwrap_or_default(),
            self.namespace,
        );
        ctx.requeue_changed_gateways(dropped).await;
    }

    async fn remove(&self, ctx: &HandlerContext) {
        let runtime = ctx.runtime();
        runtime.gateway_route_index.remove_route(self.kind, &self.key);
        // Refresh delegation peers between parent removal and count cleanup.
        let graph = match self.kind {
            ResourceKind::HTTPRoute => Some(&runtime.http_route_delegation_graph),
            ResourceKind::GRPCRoute => Some(&runtime.grpc_route_delegation_graph),
            _ => None,
        };
        if let Some(graph) = graph {
            for peer in graph.on_route_deleted(&self.key) {
                ctx.requeue(self.kind.as_str(), peer).await;
            }
        }
        let removed = runtime.attached_route_tracker.remove_route(self.kind, &self.key);
        ctx.requeue_changed_gateways(removed).await;
    }
}

/// Update the Gateway → Route index so that Gateway changes can requeue affected routes.
///
/// Returns the gateway keys the route no longer references (dropped by this
/// update) — the caller MUST requeue them via `ctx.requeue("Gateway", key)`,
/// since a coalesced delete->recreate in the workqueue skips `handler.on_delete`
/// for the previous generation and would otherwise leave the dropped Gateway's
/// derived state (e.g. `attachedRoutes`) stale.
pub(crate) fn update_gateway_route_index(
    route_kind: ResourceKind,
    route_ns: &str,
    route_name: &str,
    parent_refs: Option<&Vec<ParentReference>>,
    runtime: &ControllerRuntime,
) -> Vec<String> {
    let route_key = format!("{}/{}", route_ns, route_name);
    let empty_refs = Vec::new();
    let refs = parent_refs.unwrap_or(&empty_refs);
    runtime
        .gateway_route_index
        .update_route(route_kind, &route_key, refs, route_ns)
}

/// Remove a route from the Gateway → Route index.
pub(crate) fn remove_from_gateway_route_index(
    route_kind: ResourceKind,
    route_ns: &str,
    route_name: &str,
    runtime: &ControllerRuntime,
) {
    let route_key = format!("{}/{}", route_ns, route_name);
    runtime.gateway_route_index.remove_route(route_kind, &route_key);
}

/// Resolve the ancestor Gateways for typed EBTP targets.
///
/// Service targets walk the existing Service reference manager. AI targets
/// walk the distinct typed-backend manager, which prevents same-named Service and
/// EdgionBackend resources from sharing dependency or ancestor edges.
pub(crate) fn resolve_policy_ancestor_gateways_for_targets(
    targets: &[PolicyTargetKey],
    _policy_key: &str,
    ctx: &HandlerContext,
) -> BTreeMap<String, BTreeSet<PolicyTargetKey>> {
    let route_index = &ctx.runtime().gateway_route_index;
    let mut map: BTreeMap<String, BTreeSet<PolicyTargetKey>> = BTreeMap::new();
    for target in targets {
        let refs = match target.target_kind {
            PolicyTargetKind::Service => ctx
                .runtime()
                .service_ref_mgr
                .forwarding_routes(&format!("{}/{}", target.namespace, target.name)),
            PolicyTargetKind::EdgionBackend => ctx.runtime().backend_ref_mgr.get_refs(&target.to_string()),
        };
        for route_ref in refs {
            for gateway_key in route_index.get_gateways_for_route(
                route_ref.kind,
                &format!(
                    "{}/{}",
                    route_ref.namespace.as_deref().unwrap_or("default"),
                    route_ref.name
                ),
            ) {
                map.entry(gateway_key).or_default().insert(target.clone());
            }
        }
    }

    map
}

/// The exact Route relationships read by the policy ancestor resolver. Capture them
/// before parse subscribes to new parents and compare after the indexes converge.
pub(super) struct RoutePolicyInputs {
    owner: ResourceRef,
    parents: HashSet<String>,
    services: HashSet<String>,
    backends: HashSet<String>,
}

impl RoutePolicyInputs {
    pub(super) fn capture<K: kube::Resource + edgion_resources::ResourceMeta>(
        obj: &K,
        runtime: &ControllerRuntime,
    ) -> Option<Self> {
        let kind = K::resource_kind();
        if !kind.is_gateway_api_route() {
            return None;
        }
        let meta = obj.meta();
        let owner = ResourceRef::new(kind, meta.namespace.clone(), meta.name.clone().unwrap_or_default());
        Some(Self::read(owner, runtime))
    }

    fn read(owner: ResourceRef, runtime: &ControllerRuntime) -> Self {
        let owner_key = owner.key();
        let route_key = format!("{}/{}", owner.namespace.as_deref().unwrap_or("default"), owner.name);
        let parents = runtime
            .gateway_route_index
            .get_gateways_for_route(owner.kind, &route_key);
        let services = runtime.service_ref_mgr.forwarding_dependencies(&owner_key);
        let backends = if owner.kind == ResourceKind::HTTPRoute {
            runtime.backend_ref_mgr.get_dependencies(&owner_key)
        } else {
            Vec::new()
        };
        Self {
            owner,
            parents: parents.into_iter().collect(),
            services: services.into_iter().collect(),
            backends: backends.into_iter().collect(),
        }
    }

    pub(super) async fn requeue_changes(self, ctx: &HandlerContext) {
        let runtime = ctx.runtime();
        let current = Self::read(self.owner, runtime);
        if self.parents.is_empty() && current.parents.is_empty() {
            return;
        }
        let parents_changed = self.parents != current.parents;
        let mut policies = HashSet::new();
        // A policy may have observed either side while both parent sets were visible.
        fn visit(old: &HashSet<String>, new: &HashSet<String>, parents_changed: bool, f: impl FnMut(&String)) {
            if parents_changed {
                old.union(new).for_each(f);
            } else {
                old.symmetric_difference(new).for_each(f);
            }
        }
        visit(&self.services, &current.services, parents_changed, |target| {
            policies.extend(runtime.service_ref_mgr.policies(target))
        });
        visit(&self.backends, &current.backends, parents_changed, |target| {
            policies.extend(super::service_ref::backend_policies(&runtime.backend_ref_mgr, target))
        });
        for policy in policies {
            ctx.requeue(policy.kind_str(), policy.resource_key()).await;
        }
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/mod_test/parent_status_identity_test.rs"]
mod parent_status_identity_test;

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/mod_test.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../../../tests/support/conf_mgr/sync_runtime/resource_processor/handlers/mod.rs"]
mod test_support;
#[cfg(test)]
use test_support::*;

pub(crate) mod policy_ancestor_admission;
