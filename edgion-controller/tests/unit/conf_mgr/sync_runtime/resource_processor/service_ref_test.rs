use super::*;
use edgion_resources::ResourceKind;

#[test]
fn service_events_merge_forwarding_and_mirror_roles_without_duplicates() {
    let manager = new_service_ref_manager();
    let route = ResourceRef::new(ResourceKind::HTTPRoute, Some("ns".to_string()), "route".to_string());
    let plugin = ResourceRef::new(
        ResourceKind::EdgionPlugins,
        Some("ns".to_string()),
        "plugins".to_string(),
    );
    manager.replace_route_targets(&route, ["ns/service"].into_iter());
    manager.register_mirror("ns", "service", &route);
    manager.register_mirror("ns", "service", &plugin);

    assert_eq!(manager.forwarding_routes("ns/service"), vec![route.clone()]);
    assert_eq!(
        manager.forwarding_dependencies(&route.key()),
        vec!["ns/service".to_string()]
    );
    let policy = ResourceRef::new(ResourceKind::BackendTLSPolicy, None, "policy".into());
    manager.register_policy("ns/service".into(), policy.clone());
    assert_eq!(manager.policies("ns/service"), std::slice::from_ref(&policy));
    assert_eq!(manager.forwarding_routes("ns/service"), std::slice::from_ref(&route));
    assert_eq!(
        manager.event_refs("ns/service"),
        HashSet::from([route.clone(), plugin.clone(), policy.clone()])
    );

    manager.replace_route_targets(&route, ["ns/service"].into_iter());
    assert_eq!(manager.mirror_owners("ns", "service"), std::slice::from_ref(&plugin));
    assert_eq!(manager.forwarding_routes("ns/service"), std::slice::from_ref(&route));
    manager.replace_route_targets(&route, std::iter::empty());
    manager.register_mirror("ns", "service", &route);
    assert!(manager.forwarding_routes("ns/service").is_empty());
    assert!(manager.forwarding_dependencies(&route.key()).is_empty());
    manager.clear_value_refs(&policy);
    assert_eq!(manager.event_refs("ns/service"), HashSet::from([route.clone(), plugin]));
    manager.clear();
    assert!(manager.event_refs("ns/service").is_empty());
    assert!(manager.owner_targets(&route.key()).is_empty());
}

// Fixture helpers keep encoding and inspection of the reverse map local to this module.
impl ServiceRefManager {
    pub(crate) fn seed_forwarding(&self, target: String, route: ResourceRef) {
        assert!(route.kind.is_gateway_api_route());
        self.0.add_ref(target, route);
    }

    pub(crate) fn assert_only_mirror(&self, owner: &ResourceRef, namespace: &str, name: &str) {
        assert_eq!(
            self.owner_targets(&owner.key()),
            [format!("{MIRROR}{namespace}/{name}")]
        );
    }

    pub(crate) fn mirror_owners(&self, namespace: &str, name: &str) -> Vec<ResourceRef> {
        self.0.get_refs(&format!("{MIRROR}{namespace}/{name}"))
    }

    pub(crate) fn owner_targets(&self, owner: &str) -> Vec<String> {
        self.0.get_dependencies(owner)
    }
}
