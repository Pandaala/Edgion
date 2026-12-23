use crate::backends::gateway_backend_tls_store::get_global_gateway_backend_tls_store;
use crate::conf_sync::conf_client::scoped_handler::SharedScopeRegistry;
use crate::routes::grpc::get_global_grpc_route_managers;
use crate::routes::http::get_global_http_route_managers;
use crate::routes::tcp::get_global_tcp_route_managers;
use crate::routes::tls::get_global_tls_route_managers;
use crate::routes::udp::get_global_udp_route_managers;
use crate::runtime::matching::rebuild_gateway_tls_matcher;
use crate::runtime::server::proxy_protocol_policy::{
    get_global_proxy_protocol_policy_runtime, ProxyProtocolPolicyRuntime, SnapshotDisposition,
};
use crate::runtime::store::{get_global_gateway_store, GatewayStore, ListenerGatewayInfoStore};
use edgion_common::conf_sync::traits::ConfHandler;
use edgion_resources::constants::annotations::edgion::{key, ReadAnnotation};
use edgion_resources::prelude_resources::Gateway;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// ConfHandler implementation for Gateway.
///
/// Handles both initial full-set sync and incremental updates (add/update/remove).
/// This handler manages two stores:
/// 1. GatewayStore: Raw Gateway resources
/// 2. GatewayTlsMatcher: Port-based TLS certificate matching
///
/// Listener-level routing state is rebuilt into `ListenerGatewayInfoStore`
/// (see `GatewayHandler::rebuild_listener_routes`); per-listener route managers are
/// rebuilt when physical keys or effective serving listener membership change.
pub struct GatewayHandler {
    policy_runtime: Arc<ProxyProtocolPolicyRuntime>,
    gateway_scope: Option<String>,
    gateway_uid: Option<String>,
    shared: Arc<SharedScopeRegistry>,
}

impl GatewayHandler {
    /// The per-kind writer prepares one scoped snapshot. A rejected PROXY
    /// transition must not change any of the derived stores.
    fn publish(
        &self,
        gateways: &GatewayStore,
        changed: &HashMap<String, Arc<Gateway>>,
        reset: &dyn Fn(&str) -> bool,
    ) -> bool {
        if matches!(
            self.policy_runtime.observe_snapshot(gateways.iter()),
            SnapshotDisposition::RejectFatal
        ) {
            return false;
        }
        let before = {
            let global = get_global_gateway_store();
            let mut store = global.write();
            let backend = get_global_gateway_backend_tls_store();
            for key in store
                .entries()
                .keys()
                .filter(|key| !gateways.entries().contains_key(*key))
            {
                backend.remove(key);
            }
            for (key, gateway) in changed {
                backend.update_from_gateway(key, gateway);
            }
            std::mem::replace(&mut *store, gateways.clone())
        };
        // TLS and route publication have independent readers. Never take a
        // family writer lock while holding the Gateway store lock.
        rebuild_gateway_tls_matcher(gateways.iter());
        self.rebuild_listener_routes(&before, gateways, reset);
        true
    }

    fn rebuild_listener_routes(&self, before: &GatewayStore, gateways: &GatewayStore, reset: &dyn Fn(&str) -> bool) {
        let mut next = ListenerGatewayInfoStore::prepare(gateways.iter(), self.policy_runtime.isolated_stream_keys());
        let store = crate::runtime::store::get_listener_gateway_info_store();
        let tcp = get_global_tcp_route_managers();
        // Same order as startup. Detach old targets before any route writer
        // can read the new inventory. No family writer takes the TCP lock.
        let guard = tcp.lock_rebuild();
        let retired = next.reconcile(&store.snapshot(), before, gateways, reset);
        for key in &retired {
            match key.protocol() {
                "HTTP" | "HTTPS" => {
                    get_global_http_route_managers().retire(key);
                    get_global_grpc_route_managers().retire(key);
                }
                "TLS" => get_global_tls_route_managers().retire(key),
                "UDP" => get_global_udp_route_managers().retire(key),
                "TCP" => tcp.retire_locked(key),
                _ => {}
            }
        }
        let mut changes = store.publish(next);
        for key in &retired {
            changes.mark(key);
        }
        if changes.tcp {
            tcp.rebuild_all_listener_managers_locked();
        }
        drop(guard);
        if changes.http {
            get_global_http_route_managers().rebuild_all_listener_managers();
            get_global_grpc_route_managers().rebuild_all_listener_managers();
        }
        if changes.tls {
            get_global_tls_route_managers().rebuild_all_listener_managers();
        }
        if changes.udp {
            get_global_udp_route_managers().rebuild_all_listener_managers();
        }
        get_global_http_route_managers().refresh_delegation_gateways();
        get_global_grpc_route_managers().refresh_delegation_gateways();
    }

    pub fn new() -> Self {
        Self::new_scoped(None)
    }

    pub fn new_scoped(gateway_scope: Option<String>) -> Self {
        Self::new_with_identity(gateway_scope, None, Arc::default())
    }

    pub(crate) fn new_with_identity(
        gateway_scope: Option<String>,
        gateway_uid: Option<String>,
        shared: Arc<SharedScopeRegistry>,
    ) -> Self {
        Self {
            policy_runtime: get_global_proxy_protocol_policy_runtime(),
            gateway_scope,
            gateway_uid,
            shared,
        }
    }
}

fn gateway_in_scope(scope: Option<&str>, uid: Option<&str>, key: &str, gateway: &Gateway) -> bool {
    match scope {
        Some(scope) => scope == key && uid.is_none_or(|uid| gateway.metadata.uid.as_deref() == Some(uid)),
        None => !is_dedicated_gateway(gateway),
    }
}

fn is_dedicated_gateway(gateway: &Gateway) -> bool {
    gateway
        .annotation(key::DEDICATED_GATEWAY_INSTANCE)
        .is_some_and(|value| value == "true")
}

impl ConfHandler<Gateway> for GatewayHandler {
    fn full_set(&self, data: &HashMap<String, Arc<Gateway>>) {
        self.full_set_after_deletes(data, &|_| false);
    }

    fn full_set_after_deletes(&self, data: &HashMap<String, Arc<Gateway>>, was_deleted: &dyn Fn(&str) -> bool) {
        let dedicated: HashSet<String> = data
            .iter()
            .filter(|(_, gateway)| is_dedicated_gateway(gateway))
            .map(|(key, _)| key.clone())
            .collect();
        let scoped_data: HashMap<String, Arc<Gateway>> = data
            .iter()
            .filter(|(key, gateway)| {
                gateway_in_scope(self.gateway_scope.as_deref(), self.gateway_uid.as_deref(), key, gateway)
            })
            .map(|(key, gateway)| (key.clone(), Arc::clone(gateway)))
            .collect();
        let gateways = GatewayStore::from_snapshot(scoped_data);
        let data = gateways.entries();
        if !self.publish(&gateways, data, was_deleted) {
            return;
        }
        // Full listener entries and scoped policy publish together, including
        // same-key SNI/DNS changes that do not rebuild route tables.
        crate::plugins::publication::global_publisher().replace_gateways_after_deletes(
            data.iter()
                .map(|(key, gateway)| {
                    (
                        key.clone(),
                        crate::plugins::publication::inputs::GatewayInput::from_gateway(gateway),
                    )
                })
                .collect(),
            was_deleted,
        );
        crate::ai::reconcile_all_adaptive_plugin_dependents();
        if self.gateway_scope.is_none() {
            self.shared.replace(dedicated);
        } else {
            self.shared.set_active(!data.is_empty());
        }
        self.policy_runtime.finish_publication();
    }

    fn partial_update(
        &self,
        mut add: HashMap<String, Arc<Gateway>>,
        mut update: HashMap<String, Arc<Gateway>>,
        mut remove: HashSet<String>,
    ) {
        let mut dedicated = self.shared.snapshot();
        if self.gateway_scope.is_none() {
            for (key, gateway) in add.iter().chain(update.iter()) {
                if is_dedicated_gateway(gateway) {
                    dedicated.insert(key.clone());
                } else {
                    dedicated.remove(key);
                }
            }
            for key in &remove {
                dedicated.remove(key);
            }
        }
        if let Some(scope) = self.gateway_scope.as_deref() {
            if add.iter().chain(update.iter()).any(|(key, gateway)| {
                key == scope && !gateway_in_scope(Some(scope), self.gateway_uid.as_deref(), key, gateway)
            }) {
                remove.insert(scope.to_string());
            }
            add.retain(|key, gateway| gateway_in_scope(Some(scope), self.gateway_uid.as_deref(), key, gateway));
            update.retain(|key, gateway| gateway_in_scope(Some(scope), self.gateway_uid.as_deref(), key, gateway));
            remove.retain(|key| key == scope);
        } else {
            for (key, gateway) in add.iter().chain(update.iter()) {
                if is_dedicated_gateway(gateway) {
                    remove.insert(key.clone());
                }
            }
            add.retain(|_, gateway| !is_dedicated_gateway(gateway));
            update.retain(|_, gateway| !is_dedicated_gateway(gateway));
        }
        // A compressed add starts a new lifetime, even for UID-less resources.
        let policy_reset: HashSet<_> = remove.iter().chain(add.keys()).cloned().collect();
        add.extend(update);
        if !add.is_empty() || !remove.is_empty() {
            let mut gateways = get_global_gateway_store().read().clone();
            gateways.apply(&add, &remove);
            if !self.publish(&gateways, &add, &|key| policy_reset.contains(key)) {
                return;
            }
            let inputs = add
                .iter()
                .map(|(key, gateway)| {
                    (
                        key.clone(),
                        crate::plugins::publication::inputs::GatewayInput::from_gateway(gateway),
                    )
                })
                .collect();
            crate::plugins::publication::global_publisher().update_gateways(inputs, &policy_reset);
        }
        crate::ai::reconcile_all_adaptive_plugin_dependents();
        if self.gateway_scope.is_none() {
            self.shared.replace(dedicated);
        } else if let Some(scope) = self.gateway_scope.as_deref() {
            let active = get_global_gateway_store().read().entries().contains_key(scope);
            self.shared.set_active(active);
        }
        self.policy_runtime.finish_publication();
    }
}

pub fn create_gateway_handler() -> Box<dyn ConfHandler<Gateway> + Send + Sync> {
    Box::new(GatewayHandler::new())
}

pub(crate) fn create_scoped_gateway_handler(
    scope: Option<String>,
    uid: Option<String>,
    shared: Arc<SharedScopeRegistry>,
) -> Box<dyn ConfHandler<Gateway> + Send + Sync> {
    Box::new(GatewayHandler::new_with_identity(scope, uid, shared))
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/handler_test.rs"]
mod tests;
