use super::*;

/// The shared ancestor resolver walks Service -> Routes (service_ref_mgr)
/// -> Gateways (gateway_route_index), maps each gateway to the target
/// Service keys that reach it, and ignores non-route refs (policies also
/// register under Service keys).
#[test]
fn resolve_policy_ancestor_gateways_maps_gateways_to_services() {
    use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
    use crate::conf_mgr::ControllerRuntime;
    use edgion_resources::resources::common::ParentReference;
    use edgion_resources::ResourceKind;
    use std::sync::Arc;

    let rt = Arc::new(ControllerRuntime::default());
    let ctx = crate::conf_mgr::sync_runtime::resource_processor::HandlerContext::new(
        None,
        None,
        TriggerChain::default(),
        5,
        20,
        rt.clone(),
    );

    let gw_parent = |name: &str| ParentReference {
        group: Some("gateway.networking.k8s.io".to_string()),
        kind: Some("Gateway".to_string()),
        namespace: Some("ns".to_string()),
        name: name.to_string(),
        section_name: None,
        port: None,
    };

    // svc-a reaches gw-a via route-a; svc-b reaches gw-b via route-b.
    for (svc, route, gw) in [("svc-a", "route-a", "gw-a"), ("svc-b", "route-b", "gw-b")] {
        rt.service_ref_mgr.add_ref(
            format!("ns/{svc}"),
            ResourceRef::new(ResourceKind::HTTPRoute, Some("ns".to_string()), route.to_string()),
        );
        rt.gateway_route_index
            .update_route(ResourceKind::HTTPRoute, &format!("ns/{route}"), &[gw_parent(gw)], "ns");
    }
    // A policy ref registered under the same Service key must be ignored.
    rt.service_ref_mgr.add_ref(
        "ns/svc-a".to_string(),
        ResourceRef::new(
            ResourceKind::EdgionBackendTrafficPolicy,
            Some("ns".to_string()),
            "some-policy".to_string(),
        ),
    );

    let map = resolve_policy_ancestor_gateways("ns", &["svc-a", "svc-b"], "ns/p", &ctx);
    assert_eq!(map.len(), 2);
    assert!(map["ns/gw-a"].contains("ns/svc-a"));
    assert!(!map["ns/gw-a"].contains("ns/svc-b"));
    assert!(map["ns/gw-b"].contains("ns/svc-b"));

    // A target Service nobody routes to contributes no ancestor.
    let map = resolve_policy_ancestor_gateways("ns", &["svc-unrouted"], "ns/p", &ctx);
    assert!(map.is_empty());
}

#[test]
fn typed_ancestor_resolver_separates_same_named_service_and_backend() {
    use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
    use crate::conf_mgr::ControllerRuntime;
    use edgion_resources::resources::common::ParentReference;
    use std::sync::Arc;

    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = crate::conf_mgr::sync_runtime::resource_processor::HandlerContext::new(
        None,
        None,
        TriggerChain::default(),
        5,
        20,
        runtime.clone(),
    );
    let service_route = ResourceRef::new(ResourceKind::HTTPRoute, Some("ns".to_string()), "service".to_string());
    let ai_route = ResourceRef::new(ResourceKind::HTTPRoute, Some("ns".to_string()), "ai".to_string());
    let service_target = PolicyTargetKey {
        target_kind: PolicyTargetKind::Service,
        namespace: "ns".to_string(),
        name: "shared".to_string(),
    };
    let ai_target = PolicyTargetKey {
        target_kind: PolicyTargetKind::EdgionBackend,
        namespace: "ns".to_string(),
        name: "shared".to_string(),
    };
    runtime
        .service_ref_mgr
        .add_ref("ns/shared".to_string(), service_route.clone());
    runtime.backend_ref_mgr.add_ref(ai_target.to_string(), ai_route.clone());

    let parent = |name: &str| ParentReference {
        group: Some("gateway.networking.k8s.io".to_string()),
        kind: Some("Gateway".to_string()),
        namespace: Some("ns".to_string()),
        name: name.to_string(),
        section_name: None,
        port: None,
    };
    runtime.gateway_route_index.update_route(
        ResourceKind::HTTPRoute,
        &service_route.resource_key(),
        &[parent("service-gw")],
        "ns",
    );
    runtime.gateway_route_index.update_route(
        ResourceKind::HTTPRoute,
        &ai_route.resource_key(),
        &[parent("ai-gw")],
        "ns",
    );

    let map =
        resolve_policy_ancestor_gateways_for_targets(&[service_target.clone(), ai_target.clone()], "ns/policy", &ctx);
    assert_eq!(map["ns/service-gw"], BTreeSet::from([service_target]));
    assert_eq!(map["ns/ai-gw"], BTreeSet::from([ai_target]));
}

#[test]
fn remaining_raw_route_owners_use_semantic_gateway_ancestry_without_mirror_aliases() {
    use crate::conf_mgr::sync_runtime::resource_processor::service_ref::mirror_service_key;
    use crate::conf_mgr::ControllerRuntime;
    use edgion_resources::resources::common::ParentReference;
    use std::sync::Arc;
    for kind in [
        ResourceKind::GRPCRoute,
        ResourceKind::TCPRoute,
        ResourceKind::TLSRoute,
        ResourceKind::UDPRoute,
    ] {
        for namespace in [None, Some("default".to_string())] {
            let runtime = Arc::new(ControllerRuntime::default());
            let ctx = HandlerContext::new(None, None, Default::default(), 3, 20, runtime.clone());
            let owner = ResourceRef::new(kind, namespace, "route".into());
            let parent: ParentReference = serde_json::from_value(serde_json::json!({"name":"gateway"})).unwrap();
            runtime
                .gateway_route_index
                .update_route(kind, "default/route", &[parent], "default");
            runtime.service_ref_mgr.add_ref("default/service".into(), owner.clone());
            runtime
                .service_ref_mgr
                .add_ref(mirror_service_key("default", "mirror"), owner.clone());
            let map = resolve_policy_ancestor_gateways("default", &["service", "mirror"], "default/policy", &ctx);
            assert_eq!(map.len(), 1);
            assert_eq!(map["default/gateway"], BTreeSet::from(["default/service".to_string()]));
            assert_eq!(
                crate::conf_mgr::sync_runtime::resource_processor::service_ref::forwarding_service_dependencies(
                    &runtime.service_ref_mgr,
                    &owner.key()
                ),
                vec!["default/service"]
            );
        }
    }
}
