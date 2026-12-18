//! Service events reach all subscribers. Only forwarding Routes contribute policy ancestors.

use super::{BidirectionalRefManager, RefManagerStats, ResourceRef};
use edgion_resources::ResourceKind;
use std::collections::HashSet;

const MIRROR: &str = "request-mirror:";

#[derive(Default)]
pub struct ServiceRefManager(BidirectionalRefManager<ResourceRef>);

pub fn new_service_ref_manager() -> ServiceRefManager {
    ServiceRefManager::default()
}

impl ServiceRefManager {
    /// Retire old mirrors here. HTTPRoute registers the current mirrors before authorization.
    pub(super) fn replace_route_targets<'a>(&self, owner: &ResourceRef, desired: impl Iterator<Item = &'a str>) {
        replace_target_refs(&self.0, owner, desired);
    }

    pub(super) fn register_mirror(&self, namespace: &str, name: &str, owner: &ResourceRef) {
        self.0.add_ref(format!("{MIRROR}{namespace}/{name}"), owner.clone());
    }

    /// Subscribe even when the policy cannot yet enter the conflict index.
    pub(super) fn register_policy(&self, service: String, owner: ResourceRef) {
        self.0.add_ref(service, owner);
    }

    pub(super) fn forwarding_routes(&self, service: &str) -> Vec<ResourceRef> {
        let mut refs = self.0.get_refs(service);
        refs.retain(|r| r.kind.is_gateway_api_route());
        refs
    }

    pub(super) fn policies(&self, service: &str) -> Vec<ResourceRef> {
        backend_policies(&self.0, service)
    }

    pub(super) fn forwarding_dependencies(&self, route_key: &str) -> Vec<String> {
        let mut keys = self.0.get_dependencies(route_key);
        keys.retain(|key| !key.starts_with(MIRROR));
        keys
    }

    pub(super) fn event_refs(&self, service: &str) -> HashSet<ResourceRef> {
        let mut refs: HashSet<_> = self.0.get_refs(service).into_iter().collect();
        refs.extend(self.0.get_refs(&format!("{MIRROR}{service}")));
        refs
    }

    pub(super) fn clear_value_refs(&self, owner: &ResourceRef) {
        self.0.clear_value_refs(owner);
    }

    pub fn clear(&self) {
        self.0.clear();
    }

    pub fn stats(&self) -> RefManagerStats {
        self.0.stats()
    }
}

// Service and EdgionBackend use separate indexes with the same forwarding and policy semantics.
pub(super) fn backend_policies(manager: &BidirectionalRefManager<ResourceRef>, target: &str) -> Vec<ResourceRef> {
    let mut refs = manager.get_refs(target);
    refs.retain(|r| {
        matches!(
            r.kind,
            ResourceKind::BackendTLSPolicy | ResourceKind::EdgionBackendTrafficPolicy
        )
    });
    refs
}

pub(super) fn replace_target_refs<'a>(
    manager: &BidirectionalRefManager<ResourceRef>,
    owner: &ResourceRef,
    desired: impl Iterator<Item = &'a str>,
) {
    let mut to_add: HashSet<&str> = desired.collect();
    for key in manager.get_dependencies(&owner.key()) {
        // A concurrently reconciling policy must always see retained forwarding edges.
        if !to_add.remove(key.as_str()) {
            manager.remove_ref(&key, owner);
        }
    }
    for key in to_add {
        manager.add_ref(key.to_string(), owner.clone());
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/service_ref_test.rs"]
mod tests;
