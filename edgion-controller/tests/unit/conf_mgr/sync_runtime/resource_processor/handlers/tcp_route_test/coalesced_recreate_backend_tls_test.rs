//! Route lifecycle tests for backend policy ancestors and stale dependency cleanup.

use super::TcpRouteHandler;
use crate::conf_mgr::sync_runtime::resource_processor::{
    handlers::BackendTlsPolicyHandler, LocalRawStore, RawStore, ResourceProcessor,
};
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::prelude_resources::{BackendTLSPolicy, TCPRoute};
use edgion_resources::resources::tcp_route::{TCPBackendRef, TCPRouteRule, TCPRouteSpec};
use edgion_resources::ResourceKind;
use kube::api::ObjectMeta;
use std::sync::Arc;

fn tcp_route_with_backend(svc: &str) -> TCPRoute {
    TCPRoute {
        metadata: ObjectMeta {
            name: Some("r1".to_string()),
            namespace: Some("default".to_string()),
            ..Default::default()
        },
        spec: TCPRouteSpec {
            current_status: None,
            resolved_status_controller: None,
            parent_refs: None,
            rules: Some(vec![TCPRouteRule {
                backend_refs: Some(vec![TCPBackendRef {
                    name: svc.to_string(),
                    namespace: None,
                    port: Some(80),
                    weight: None,
                    group: None,
                    kind: None,
                    ref_denied: None,
                }]),
            }]),
            resolved_listeners: None,
            resolved_listener_attachments: None,
        },
        status: None,
    }
}

#[tokio::test]
async fn coalesced_recreate_requeues_btp_on_dropped_backend_service() {
    use serde_json::json;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let runtime = Arc::new(ControllerRuntime::default());
    let policies = Arc::new(ResourceProcessor::new(
        "BackendTLSPolicy",
        16,
        Arc::new(BackendTlsPolicyHandler::default()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(policies.clone());
    let policy: BackendTLSPolicy = serde_json::from_value(json!({
        "metadata": {"name": "policy", "namespace": "default"},
        "spec": {
            "targetRefs": [{"group": "", "kind": "Service", "name": "svc-a", "sectionName": "https"}],
            "validation": {"hostname": "app.example.com", "wellKnownCACertificates": "System"}
        }
    }))
    .unwrap();
    policies.on_init_apply(policy.clone(), None).await;
    let routes = ResourceProcessor::new("TCPRoute", 16, Arc::new(TcpRouteHandler::default()), runtime);
    let raw = Arc::new(LocalRawStore::new());
    routes.set_raw_store(raw.clone());
    let mut route = tcp_route_with_backend("svc-a");
    let key = "default/r1";
    let queue = policies.workqueue();

    for (parents, backend, expected) in [
        (vec![], "svc-a", None),
        (vec!["edge-a"], "svc-a", Some(vec!["edge-a"])),
        (vec!["edge-a", "edge-b"], "svc-a", Some(vec!["edge-a", "edge-b"])),
        (vec!["edge-b"], "svc-a", Some(vec!["edge-b"])),
        (vec!["edge-b"], "svc-b", Some(vec![])),
    ] {
        let before = queue.metrics().delayed_total.load(Ordering::Relaxed);
        route.spec.parent_refs = Some(
            parents
                .iter()
                .map(|name| serde_json::from_value(json!({"name":name})).unwrap())
                .collect(),
        );
        route.spec.rules.as_mut().unwrap()[0].backend_refs.as_mut().unwrap()[0].name = backend.into();
        if backend == "svc-b" {
            // Delete and recreate before dequeue. The worker only observes the new backend.
            raw.remove(key);
            routes.on_event_key(key.into()).await;
            route.metadata.uid = Some("replacement".into());
        }
        raw.upsert(key.into(), Arc::new(route.clone()));
        routes.on_event_key(key.into()).await;
        assert_eq!(routes.workqueue().len(), 1);
        let item = routes.workqueue().dequeue().await.unwrap();
        routes
            .process_work_item(
                &item.key,
                raw.get(&item.key).map(|r| (*r).clone()),
                None,
                item.trigger_chain,
            )
            .await;
        routes.workqueue().done(&item.key);
        assert_eq!(
            queue.metrics().delayed_total.load(Ordering::Relaxed) - before,
            u64::from(expected.is_some())
        );
        if let Some(ancestors) = expected {
            let item = tokio::time::timeout(Duration::from_secs(3), queue.dequeue())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.key, "default/policy");
            policies
                .process_work_item(&item.key, Some(policy.clone()), None, item.trigger_chain)
                .await;
            queue.done(&item.key);
            let published = policies.get("default/policy").unwrap();
            let names: Vec<_> = published
                .status
                .as_ref()
                .unwrap()
                .ancestors
                .iter()
                .map(|a| a.ancestor_ref.name.as_str())
                .collect();
            assert_eq!(names, ancestors);
        }
    }
}

#[tokio::test]
async fn multi_rule_update_withdraws_old_route_without_dependency_residue() {
    use crate::conf_mgr::sync_runtime::resource_processor::{
        handlers::GatewayHandler, HandlerContext, ProcessorHandler,
    };

    let runtime = Arc::new(ControllerRuntime::default());
    let processor =
        ResourceProcessor::<TCPRoute>::new("TCPRoute", 100, Arc::new(TcpRouteHandler::default()), runtime.clone());
    let mut valid = tcp_route_with_backend("svc-a");
    let parents = |name: &str| Some(serde_json::from_value(serde_json::json!([{"name": name}])).unwrap());
    valid.spec.parent_refs = parents("published");
    let mut invalid = valid.clone();
    invalid.spec.parent_refs = parents("rejected");
    let check_index = |published: bool| {
        let index = &runtime.gateway_route_index;
        let route = (ResourceKind::TCPRoute, "default/r1".to_string());
        assert_eq!(
            index.get_routes_for_gateway("default/published").contains(&route),
            published
        );
        assert!(index.get_routes_for_gateway("default/rejected").is_empty());
    };
    invalid.spec.rules.as_mut().unwrap().push(TCPRouteRule {
        backend_refs: Some(vec![TCPBackendRef {
            name: "svc-b".to_string(),
            namespace: None,
            port: Some(80),
            weight: None,
            group: None,
            kind: None,
            ref_denied: None,
        }]),
    });

    // A rejected route does not subscribe. Its rejection must not depend on
    // whether the parent was available when status was computed.
    let handler = TcpRouteHandler::default();
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    runtime.processor_registry.register(gateways.clone());
    for present in [false, true] {
        if present {
            gateways.save(
                serde_json::from_value(serde_json::json!({
                    "metadata": {"namespace": "default", "name": "rejected"},
                    "spec": {"gatewayClassName": "test", "listeners": [{"name":"tcp","protocol":"TCP","port":8080}]}
                }))
                .unwrap(),
                None,
            );
        }
        let mut route = invalid.clone();
        let errors = handler.validate(&route, &ctx);
        handler.update_status(&mut route, &ctx, &errors);
        let status = route.status.unwrap();
        let accepted = status.parents[0]
            .conditions
            .iter()
            .find(|c| c.type_ == "Accepted")
            .unwrap();
        assert_eq!(accepted.reason, "Invalid");
        assert!(route.spec.resolved_listeners.is_none());
        assert!(route.spec.resolved_listener_attachments.is_none());
    }

    processor.on_init_apply(invalid.clone(), None).await;
    check_index(false);
    assert!(processor.get("default/r1").is_none());
    assert!(runtime.service_ref_mgr.forwarding_routes("default/svc-a").is_empty());
    assert!(runtime.service_ref_mgr.forwarding_routes("default/svc-b").is_empty());

    processor.on_init_apply(valid.clone(), None).await;
    check_index(true);
    assert!(processor.get("default/r1").is_some());
    assert!(!runtime.service_ref_mgr.forwarding_routes("default/svc-a").is_empty());

    processor.on_init_apply(invalid.clone(), None).await;
    check_index(false);
    processor.on_init_apply(invalid, None).await;
    check_index(false);
    assert!(processor.get("default/r1").is_none());
    assert!(runtime.service_ref_mgr.forwarding_routes("default/svc-a").is_empty());
    assert!(runtime.service_ref_mgr.forwarding_routes("default/svc-b").is_empty());

    processor.on_init_apply(valid, None).await;
    check_index(true);
    assert!(processor.get("default/r1").is_some());
    assert!(!runtime.service_ref_mgr.forwarding_routes("default/svc-a").is_empty());
}
