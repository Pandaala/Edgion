//! Locks the coalescing guarantee: a delete->recreate that changes parentRefs
//! must requeue the dropped parent Gateway even though handler.on_delete never
//! ran (the workqueue coalesces by key).

use super::HttpRouteHandler;
use crate::conf_mgr::sync_runtime::resource_processor::{HandlerContext, ProcessorHandler, ResourceProcessor};
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::prelude_resources::{Gateway, HTTPRoute};
use edgion_resources::resources::common::ParentReference;
use edgion_resources::resources::http_route::HTTPRouteSpec;
use kube::api::ObjectMeta;
use std::sync::Arc;

struct GwNoop;
#[async_trait::async_trait]
impl ProcessorHandler<Gateway> for GwNoop {}

fn route_with_parent(gw_name: &str) -> HTTPRoute {
    HTTPRoute {
        metadata: ObjectMeta {
            name: Some("r1".to_string()),
            namespace: Some("default".to_string()),
            ..Default::default()
        },
        spec: HTTPRouteSpec {
            current_status: None,
            resolved_status_controller: None,
            parent_refs: Some(vec![ParentReference {
                group: None,
                kind: None,
                namespace: Some("default".to_string()),
                name: gw_name.to_string(),
                section_name: None,
                port: None,
            }]),
            hostnames: None,
            resolved_hostnames: None,
            resolved_listener_grants: Vec::new(),
            resolved_listeners: None,
            invalid_rule_indices: None,
            rules: None,
            resolved_delegation_keys: Vec::new(),
            use_default_gateways: None,
        },
        status: None,
    }
}

#[tokio::test]
async fn coalesced_recreate_requeues_dropped_parent_gateway() {
    let runtime = Arc::new(ControllerRuntime::default());

    // Register a Gateway processor so ctx.requeue("Gateway", ...) has a queue
    // we can observe.
    let gw_processor = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        100,
        Arc::new(GwNoop),
        runtime.clone(),
    ));
    runtime.processor_registry.register(gw_processor.clone());

    let handler = HttpRouteHandler::new("edgion.io/gateway-controller".to_string());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 3, 20, runtime.clone());

    // Registering an as-yet unaccepted parent cannot change its listener counts.
    handler.on_change(&route_with_parent("gw-a"), &ctx).await;
    let queue = gw_processor.workqueue();
    let scheduled = || queue.metrics().delayed_total.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(scheduled(), 0);

    // A coalesced recreation must still refresh its dropped parent.
    handler.on_change(&route_with_parent("gw-b"), &ctx).await;
    assert_eq!(scheduled(), 1);
    let item = tokio::time::timeout(std::time::Duration::from_secs(3), queue.dequeue())
        .await
        .expect("dropped Gateway was not queued")
        .unwrap();
    assert_eq!(item.key, "default/gw-a");
    queue.done(&item.key);
}

#[tokio::test]
async fn coalesced_service_ai_retarget_requeues_dropped_policies_and_restores_mirror_role() {
    use crate::conf_mgr::sync_runtime::resource_processor::service_ref::{
        forwarding_service_dependencies, mirror_service_key,
    };
    use crate::conf_mgr::sync_runtime::resource_processor::{ProcessResult, ResourceRef};
    use edgion_resources::{EdgionBackendTrafficPolicy, ResourceKind};
    struct PolicyNoop;
    #[async_trait::async_trait]
    impl ProcessorHandler<EdgionBackendTrafficPolicy> for PolicyNoop {}
    let runtime = Arc::new(ControllerRuntime::default());
    let policies = Arc::new(ResourceProcessor::<EdgionBackendTrafficPolicy>::new(
        "EdgionBackendTrafficPolicy",
        16,
        Arc::new(PolicyNoop),
        runtime.clone(),
    ));
    runtime.processor_registry.register(policies.clone());
    let service_policy = ResourceRef::new(
        ResourceKind::EdgionBackendTrafficPolicy,
        Some("default".into()),
        "service-policy".into(),
    );
    let ai_policy = ResourceRef::new(
        ResourceKind::EdgionBackendTrafficPolicy,
        Some("default".into()),
        "ai-policy".into(),
    );
    runtime
        .service_ref_mgr
        .add_ref("default/service".into(), service_policy);
    runtime
        .backend_ref_mgr
        .add_ref("edgion.io/EdgionBackend/default/models".into(), ai_policy);
    let ctx = HandlerContext::new(None, None, Default::default(), 3, 20, runtime.clone());
    let handler = HttpRouteHandler::default();
    let owner = ResourceRef::new(ResourceKind::HTTPRoute, Some("default".into()), "route".into());
    let route = |ai: bool| -> HTTPRoute {
        serde_json::from_value(serde_json::json!({
            "metadata":{"name":"route","namespace":"default"},
            "spec":{"rules":[{"backendRefs":[if ai {
                serde_json::json!({"group":"edgion.io","kind":"EdgionBackend","name":"models"})
            }else{serde_json::json!({"name":"service","port":80})}],
                "filters":[{"type":"RequestMirror","requestMirror":{"backendRef":{"name":"mirror","port":8080}}}]
            }]}
        }))
        .unwrap()
    };
    assert!(matches!(
        handler.parse(route(false), &ctx).await,
        ProcessResult::Continue(_)
    ));
    assert_eq!(
        forwarding_service_dependencies(&runtime.service_ref_mgr, &owner.key()),
        vec!["default/service"]
    );
    assert_eq!(
        runtime
            .service_ref_mgr
            .get_refs(&mirror_service_key("default", "mirror")),
        vec![owner.clone()]
    );
    assert!(matches!(
        handler.parse(route(true), &ctx).await,
        ProcessResult::Continue(_)
    ));
    let mut seen = std::collections::HashSet::new();
    while seen.len() < 2 {
        let item = tokio::time::timeout(std::time::Duration::from_secs(3), policies.workqueue().dequeue())
            .await
            .expect("retarget must requeue both affected policies")
            .expect("queue remains open");
        seen.insert(item.key.clone());
        policies.workqueue().done(&item.key);
    }
    assert_eq!(
        seen,
        std::collections::HashSet::from(["default/service-policy".into(), "default/ai-policy".into()])
    );
    assert!(forwarding_service_dependencies(&runtime.service_ref_mgr, &owner.key()).is_empty());
    assert_eq!(
        runtime
            .service_ref_mgr
            .get_refs(&mirror_service_key("default", "mirror")),
        vec![owner.clone()]
    );
    assert!(runtime
        .backend_ref_mgr
        .get_refs("edgion.io/EdgionBackend/default/models")
        .contains(&owner));
    assert!(matches!(
        handler.parse(route(false), &ctx).await,
        ProcessResult::Continue(_)
    ));
    let item = tokio::time::timeout(std::time::Duration::from_secs(3), policies.workqueue().dequeue())
        .await
        .expect("dropped AI policy must requeue")
        .unwrap();
    assert_eq!(item.key, "default/ai-policy");
    policies.workqueue().done(&item.key);
    assert!(!runtime
        .backend_ref_mgr
        .get_refs("edgion.io/EdgionBackend/default/models")
        .contains(&owner));
    assert_eq!(
        forwarding_service_dependencies(&runtime.service_ref_mgr, &owner.key()),
        vec!["default/service"]
    );
    assert_eq!(
        runtime
            .service_ref_mgr
            .get_refs(&mirror_service_key("default", "mirror")),
        vec![owner]
    );
}

#[tokio::test]
async fn mirror_service_worker_uses_raw_none_key_and_latest_recreated_owner() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::ServiceHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::service_ref::mirror_service_key;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, RawStore, ResourceRef};
    use edgion_resources::ResourceKind;
    use k8s_openapi::api::core::v1::Service;
    let runtime = Arc::new(ControllerRuntime::default());
    let routes = Arc::new(ResourceProcessor::<HTTPRoute>::new(
        "HTTPRoute",
        16,
        Arc::new(HttpRouteHandler::default()),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    routes.set_raw_store(raw.clone());
    runtime.processor_registry.register(routes.clone());
    let services = Arc::new(ResourceProcessor::<Service>::new(
        "Service",
        16,
        Arc::new(ServiceHandler::new()),
        runtime.clone(),
    ));
    let service_raw = Arc::new(LocalRawStore::new());
    services.set_raw_store(service_raw.clone());
    runtime.processor_registry.register(services.clone());
    let mut route: HTTPRoute = serde_json::from_value(serde_json::json!({"metadata":{"name":"mirror-root","uid":"old","generation":1},"spec":{"rules":[{"filters":[{"type":"RequestMirror","requestMirror":{"backendRef":{"name":"shadow","port":80}}}]}]}})).unwrap();
    raw.upsert("mirror-root".into(), Arc::new(route.clone()));
    async fn route_worker(routes: &ResourceProcessor<HTTPRoute>, raw: &LocalRawStore<HTTPRoute>) {
        let queue = routes.workqueue();
        let item = tokio::time::timeout(std::time::Duration::from_secs(3), queue.dequeue())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.key, "mirror-root");
        let source = raw.get(&item.key).map(|value| (*value).clone());
        routes
            .process_work_item(&item.key, source, None, item.trigger_chain)
            .await;
        queue.done(&item.key);
    }
    routes.on_event_key("mirror-root".into()).await;
    route_worker(&routes, &raw).await;
    let root = ResourceRef::new(ResourceKind::HTTPRoute, None, "mirror-root".into());
    assert_eq!(
        runtime
            .service_ref_mgr
            .get_refs(&mirror_service_key("default", "shadow")),
        vec![root.clone()]
    );
    for (index, present) in [true, false, true].into_iter().enumerate() {
        route.metadata.generation = Some(index as i64 + 2);
        route.metadata.uid = Some(format!("replacement-{index}"));
        raw.remove("mirror-root");
        raw.upsert("mirror-root".into(), Arc::new(route.clone()));
        if present {
            let service: Service = serde_json::from_value(serde_json::json!({"metadata":{"name":"shadow","namespace":"default","uid":format!("service-{index}")}})).unwrap();
            service_raw.upsert("default/shadow".into(), Arc::new(service));
        } else {
            service_raw.remove("default/shadow");
        }
        services.on_event_key("default/shadow".into()).await;
        let queue = services.workqueue();
        let item = queue.dequeue().await.unwrap();
        let source = service_raw.get(&item.key).map(|value| (*value).clone());
        services
            .process_work_item(&item.key, source, None, item.trigger_chain)
            .await;
        queue.done(&item.key);
        route_worker(&routes, &raw).await;
        let published = routes.get("mirror-root").unwrap();
        assert_eq!(published.metadata.uid, route.metadata.uid);
        assert_eq!(published.metadata.generation, route.metadata.generation);
        assert_eq!(
            runtime
                .service_ref_mgr
                .get_refs(&mirror_service_key("default", "shadow")),
            vec![root.clone()]
        );
    }
    // The slice is published for Gateway discovery without waking the mirror owner.
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EndpointSliceHandler;
    use k8s_openapi::api::discovery::v1::EndpointSlice;
    let slices = Arc::new(ResourceProcessor::<EndpointSlice>::new(
        "EndpointSlice",
        16,
        Arc::new(EndpointSliceHandler::new()),
        runtime.clone(),
    ));
    let slice_raw = Arc::new(LocalRawStore::new());
    slices.set_raw_store(slice_raw.clone());
    runtime.processor_registry.register(slices.clone());
    let slice: EndpointSlice = serde_json::from_value(serde_json::json!({"metadata":{"name":"shadow-slice","namespace":"default","labels":{"kubernetes.io/service-name":"shadow"}},"addressType":"IPv4","endpoints":[]})).unwrap();
    slice_raw.upsert("default/shadow-slice".into(), Arc::new(slice));
    let route_queue_metrics = routes.workqueue().metrics();
    let before_slice = route_queue_metrics
        .delayed_total
        .load(std::sync::atomic::Ordering::Relaxed);
    slices.on_event_key("default/shadow-slice".into()).await;
    let queue = slices.workqueue();
    let item = queue.dequeue().await.unwrap();
    slices
        .process_work_item(
            &item.key,
            slice_raw.get(&item.key).map(|value| (*value).clone()),
            None,
            item.trigger_chain,
        )
        .await;
    queue.done(&item.key);
    assert!(slices.get("default/shadow-slice").is_some());
    assert_eq!(
        route_queue_metrics
            .delayed_total
            .load(std::sync::atomic::Ordering::Relaxed),
        before_slice
    );
    assert_eq!(routes.get("mirror-root").unwrap().metadata.uid, route.metadata.uid);
    route.spec.rules = Some(vec![]);
    raw.upsert("mirror-root".into(), Arc::new(route));
    routes.on_event_key("mirror-root".into()).await;
    route_worker(&routes, &raw).await;
    assert!(runtime
        .service_ref_mgr
        .get_refs(&mirror_service_key("default", "shadow"))
        .is_empty());
    raw.remove("mirror-root");
    routes.on_event_key("mirror-root".into()).await;
    route_worker(&routes, &raw).await;
    assert!(routes.get("mirror-root").is_none());
}
