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
    use crate::conf_mgr::sync_runtime::resource_processor::service_ref::mirror_service_key;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, RawStore, ResourceRef};
    use crate::conf_mgr::sync_runtime::workqueue::Workqueue;
    use edgion_resources::{BackendTLSPolicy, EdgionBackendTrafficPolicy, ResourceKind};
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    struct Observer;
    #[async_trait::async_trait]
    impl ProcessorHandler<EdgionBackendTrafficPolicy> for Observer {}
    #[async_trait::async_trait]
    impl ProcessorHandler<BackendTLSPolicy> for Observer {}

    async fn assert_notifications(queue: &Workqueue, before: u64, expected: &[&str]) {
        let scheduled = queue.metrics().delayed_total.load(Ordering::Relaxed) - before;
        assert_eq!(scheduled, expected.len() as u64, "expected {expected:?}");
        let mut seen = BTreeSet::new();
        for _ in expected {
            let item = tokio::time::timeout(Duration::from_secs(3), queue.dequeue())
                .await
                .unwrap()
                .unwrap();
            seen.insert(item.key.clone());
            queue.done(&item.key);
        }
        assert_eq!(seen, expected.iter().map(|name| format!("default/{name}")).collect());
    }

    let runtime = Arc::new(ControllerRuntime::default());
    let policies = Arc::new(ResourceProcessor::<EdgionBackendTrafficPolicy>::new(
        "EdgionBackendTrafficPolicy",
        16,
        Arc::new(Observer),
        runtime.clone(),
    ));
    let tls = Arc::new(ResourceProcessor::<BackendTLSPolicy>::new(
        "BackendTLSPolicy",
        16,
        Arc::new(Observer),
        runtime.clone(),
    ));
    runtime.processor_registry.register(policies.clone());
    runtime.processor_registry.register(tls.clone());
    let policy = |kind, name: &str| ResourceRef::new(kind, Some("default".into()), name.into());
    let traffic = ResourceKind::EdgionBackendTrafficPolicy;
    let ai_key = "edgion.io/EdgionBackend/default/models";
    for (target, name) in [
        ("models", "service"),
        ("common", "common"),
        ("models", "shared"),
        ("mirror-a", "mirror"),
        ("mirror-b", "mirror"),
    ] {
        runtime
            .service_ref_mgr
            .add_ref(format!("default/{target}"), policy(traffic, name));
    }
    for name in ["ai", "shared"] {
        runtime.backend_ref_mgr.add_ref(ai_key.into(), policy(traffic, name));
    }
    runtime
        .backend_ref_mgr
        .add_ref(ai_key.into(), policy(ResourceKind::BackendTLSPolicy, "tls"));
    let routes = Arc::new(ResourceProcessor::new(
        "HTTPRoute",
        16,
        Arc::new(HttpRouteHandler::default()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(routes.clone());
    let raw = Arc::new(LocalRawStore::new());
    routes.set_raw_store(raw.clone());
    let key = "default/route";
    let owner = ResourceRef::new(ResourceKind::HTTPRoute, Some("default".into()), "route".into());

    // The Service and EdgionBackend deliberately have the same name. Only changes
    // to their forwarding relationship with a Gateway affect the corresponding policy.
    let gateway = json!([{"name":"edge", "sectionName":"http"}]);
    let section = json!([{"name":"edge", "sectionName":"https"}]);
    let additional = json!([{"name":"edge", "sectionName":"https"}, {"name":"extra"}]);
    let no_gateways = json!([]);
    for (target, parents, mirror, affected, tls_affected) in [
        (
            "Service",
            &gateway,
            "mirror-a",
            vec!["service", "shared", "common"],
            false,
        ),
        ("Service", &section, "mirror-b", vec![], false),
        (
            "EdgionBackend",
            &section,
            "mirror-b",
            vec!["ai", "service", "shared"],
            true,
        ),
        ("EdgionBackend", &section, "mirror-b", vec![], false),
        (
            "EdgionBackend",
            &additional,
            "mirror-b",
            vec!["ai", "shared", "common"],
            true,
        ),
        ("", &additional, "mirror-b", vec!["ai", "shared"], true),
        ("", &no_gateways, "mirror-b", vec!["common"], false),
        ("Service", &no_gateways, "mirror-b", vec![], false),
        // Early subscription can expose the old target to the newly added parent.
        (
            "EdgionBackend",
            &section,
            "mirror-b",
            vec!["ai", "shared", "common", "service"],
            true,
        ),
    ] {
        let mut rules = vec![json!({"backendRefs":[{"name":"common","port":80}],
            "filters":[{"type":"RequestMirror","requestMirror":{"backendRef":{"name":mirror,"port":80}}}]})];
        if target == "Service" {
            rules.push(json!({"backendRefs":[{"name":"models","port":80}]}));
        } else if target == "EdgionBackend" {
            rules.push(json!({"backendRefs":[{"group":"edgion.io","kind":"EdgionBackend","name":"models"}]}));
        }
        let uid = if target == "Service" { "old" } else { "replacement" };
        let route = serde_json::from_value(json!({
            "metadata":{"name":"route","namespace":"default","uid":uid},
            "spec":{"parentRefs":parents,"rules":rules}
        }))
        .unwrap();
        let traffic_queue = policies.workqueue();
        let tls_queue = tls.workqueue();
        let before = traffic_queue.metrics().delayed_total.load(Ordering::Relaxed);
        let tls_before = tls_queue.metrics().delayed_total.load(Ordering::Relaxed);
        if raw.get(key).is_some_and(|r| r.metadata.uid.as_deref() != Some(uid)) {
            raw.remove(key);
            routes.on_event_key(key.into()).await;
        }
        raw.upsert(key.into(), Arc::new(route));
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
            routes.workqueue().metrics().delayed_total.load(Ordering::Relaxed),
            0,
            "a Route sharing the target must never be requeued as a policy"
        );
        assert_notifications(&traffic_queue, before, &affected).await;
        assert_notifications(&tls_queue, tls_before, if tls_affected { &["tls"] } else { &[] }).await;
        assert_eq!(
            runtime.service_ref_mgr.get_refs("default/models").contains(&owner),
            target == "Service"
        );
        assert_eq!(
            runtime.backend_ref_mgr.get_refs(ai_key).contains(&owner),
            target == "EdgionBackend"
        );
        for candidate in ["mirror-a", "mirror-b"] {
            assert_eq!(
                runtime
                    .service_ref_mgr
                    .get_refs(&mirror_service_key("default", candidate))
                    .contains(&owner),
                candidate == mirror
            );
        }
    }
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
