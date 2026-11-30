use super::*;
use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ProcessorHandler, RawStore, ResourceProcessor};

struct Passthrough;
#[async_trait::async_trait]
impl ProcessorHandler<GatewayClass> for Passthrough {}
#[async_trait::async_trait]
impl ProcessorHandler<Gateway> for Passthrough {}
#[async_trait::async_trait]
impl ProcessorHandler<HTTPRoute> for Passthrough {}

struct Fixture {
    runtime: Arc<ControllerRuntime>,
    classes: Arc<ResourceProcessor<GatewayClass>>,
    class_raw: Arc<LocalRawStore<GatewayClass>>,
    gateway_processor: Arc<ResourceProcessor<Gateway>>,
    route_processor: Arc<ResourceProcessor<HTTPRoute>>,
    gateways: Arc<LocalRawStore<Gateway>>,
    routes: Arc<LocalRawStore<HTTPRoute>>,
}

impl Fixture {
    async fn new(selected: &str) -> Self {
        let runtime = Arc::new(ControllerRuntime::default());
        runtime.set_status_identity(KubernetesStatusIdentity {
            controller_name: "example.com/controller".into(),
        });
        let classes = Arc::new(ResourceProcessor::new(
            "GatewayClass",
            16,
            Arc::new(Passthrough),
            runtime.clone(),
        ));
        let class_raw = Arc::new(LocalRawStore::new());
        classes.set_raw_store(class_raw.clone());
        runtime.processor_registry.register(classes.clone());
        for name in ["a", "b"] {
            let class: GatewayClass = serde_json::from_value(json!({"metadata":{"name":name,"uid":name},
                    "spec":{"controllerName":if name == selected {"example.com/controller"} else {"example.com/foreign"}}}))
                .unwrap();
            class_raw.upsert(name.into(), Arc::new(class.clone()));
            classes.on_init_apply(class, None).await;
        }
        let gateway_processor = Arc::new(ResourceProcessor::new(
            "Gateway",
            16,
            Arc::new(Passthrough),
            runtime.clone(),
        ));
        let gateways = Arc::new(LocalRawStore::new());
        gateway_processor.set_raw_store(gateways.clone());
        runtime.processor_registry.register(gateway_processor.clone());
        for name in ["a", "b"] {
            let gateway: Gateway =
                serde_json::from_value(json!({"metadata":{"namespace":"apps","name":name,"uid":name},
                    "spec":{"gatewayClassName":name,"listeners":[{"name":"http","port":80,"protocol":"HTTP"}]}}))
                .unwrap();
            gateways.upsert(format!("apps/{name}"), Arc::new(gateway.clone()));
            gateway_processor.on_init_apply(gateway, None).await;
        }
        let route_processor = Arc::new(ResourceProcessor::new(
            "HTTPRoute",
            16,
            Arc::new(Passthrough),
            runtime.clone(),
        ));
        let routes = Arc::new(LocalRawStore::new());
        route_processor.set_raw_store(routes.clone());
        runtime.processor_registry.register(route_processor.clone());
        Self {
            runtime,
            classes,
            class_raw,
            gateway_processor,
            route_processor,
            gateways,
            routes,
        }
    }

    fn route(&self, name: &str, parents: Value) {
        let route = serde_json::from_value(json!({"metadata":{"namespace":"apps","name":name,"uid":name},
                "spec":{"parentRefs":parents}}))
        .unwrap();
        self.routes.upsert(format!("apps/{name}"), Arc::new(route));
    }
}

fn parent(name: &str) -> ParentReference {
    serde_json::from_value(json!({"name":name})).unwrap()
}

fn entry(name: &str, message: &str) -> Value {
    json!({"parentRef":{"name":name},"controllerName":"example.com/controller",
            "conditions":[{"type":"Accepted","status":"True","reason":"Accepted","message":message}]})
}

#[tokio::test]
async fn one_controller_owns_parents_across_both_matching_classes() {
    let fixture = Fixture::new("a").await;
    let mut second = (*fixture.class_raw.get("b").unwrap()).clone();
    second.spec.controller_name = "example.com/controller".into();
    fixture.class_raw.upsert("b".into(), Arc::new(second.clone()));
    fixture.classes.on_init_apply(second, None).await;
    let resource = json!({"spec":{"parentRefs":[{"name":"a"},{"name":"b"}]}});
    let computed = json!({"parents":[entry("a", "local a"),entry("b", "local b")]});
    let (local, persisted) = native_status_projection(
        "HTTPRoute",
        "apps",
        &resource,
        &json!({"parents":[]}),
        &computed,
        &fixture.runtime,
    )
    .unwrap();
    assert_eq!(local, computed);
    assert_eq!(persisted, computed);
    assert!(serving_gateway("apps", "a", &fixture.runtime).is_some());
    assert!(serving_gateway("apps", "b", &fixture.runtime).is_some());
}

#[tokio::test]
async fn missing_owner_is_historical_only_and_removed_spec_cleans_our_controller() {
    let fixture = Fixture::new("a").await;
    fixture.gateways.remove("apps/a");
    let resource = json!({"spec":{"parentRefs":[{"name":"a"}]}});
    let mut foreign = entry("a", "foreign");
    foreign["controllerName"] = json!("other.example/controller");
    let observed = json!({"parents":[entry("a", "historical"),foreign.clone()]});
    let computed = json!({"parents":[entry("a", "missing")]});
    let (local, persisted) =
        native_status_projection("HTTPRoute", "apps", &resource, &observed, &computed, &fixture.runtime).unwrap();
    assert_eq!(local["parents"], json!([]));
    assert_eq!(persisted, observed);
    let (_, cleared) = native_status_projection(
        "HTTPRoute",
        "apps",
        &json!({"spec":{}}),
        &observed,
        &json!({"parents":[]}),
        &fixture.runtime,
    )
    .unwrap();
    assert_eq!(cleared["parents"], json!([foreign]));
}

#[tokio::test]
async fn reverse_writer_uses_first_explicit_choice_without_visible_fallback() {
    let fixture = Fixture::new("b").await;
    fixture.route("root", json!([{"name":"b"},{"name":"a"}]));
    let lock: ParentReference = serde_json::from_value(json!({"name":"root","kind":"HTTPRoute"})).unwrap();
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
    fixture.gateways.remove("apps/a");
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
    fixture.route(
        "root",
        json!([{"group":"","kind":"Unsupported","name":"first"},{"name":"b"}]),
    );
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
}

#[tokio::test]
async fn three_level_reverse_chain_missing_create_transfer_delete_and_cycle() {
    let fixture = Fixture::new("a").await;
    let lock: ParentReference = serde_json::from_value(json!({"name":"leaf","kind":"HTTPRoute"})).unwrap();
    fixture.route("leaf", json!([{"name":"middle","kind":"HTTPRoute"}]));
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
    fixture.route("middle", json!([{"name":"root","kind":"HTTPRoute"}]));
    fixture.route("root", json!([{"name":"a"}]));
    assert!(attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
    fixture.route("root", json!([{"name":"b"}]));
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
    fixture.routes.remove("apps/root");
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
    fixture.route("root", json!([{"name":"leaf","kind":"HTTPRoute"}]));
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
}

#[tokio::test]
async fn reverse_nonwriter_keeps_local_diagnostics_without_overwriting_api_entry() {
    let fixture = Fixture::new("b").await;
    fixture.route("root", json!([{"name":"a"},{"name":"b"}]));
    let mut raw = entry("root", "persisted owner");
    raw["parentRef"]["kind"] = json!("HTTPRoute");
    let mut computed = raw.clone();
    computed["conditions"][0]["message"] = json!("local diagnosis");
    let resource = json!({"spec":{"parentRefs":[{"name":"root","kind":"HTTPRoute"}]}});
    let (local, persisted) = native_status_projection(
        "HTTPRoute",
        "apps",
        &resource,
        &json!({"parents":[raw.clone()]}),
        &json!({"parents":[computed.clone()]}),
        &fixture.runtime,
    )
    .unwrap();
    assert_eq!(local["parents"], json!([computed]));
    assert_eq!(persisted["parents"], json!([raw]));
}

#[tokio::test]
async fn serving_selector_rejects_foreign_class_and_stale_published_incarnation() {
    let fixture = Fixture::new("a").await;
    assert!(serving_gateway("apps", "a", &fixture.runtime).is_some());
    assert!(serving_gateway("apps", "b", &fixture.runtime).is_none());
    let mut recreated = (*fixture.gateways.get("apps/a").unwrap()).clone();
    recreated.metadata.uid = Some("new-uid".into());
    fixture.gateways.upsert("apps/a".into(), Arc::new(recreated));
    assert!(serving_gateway("apps", "a", &fixture.runtime).is_none());
    assert!(parent_is_owned(&parent("a"), "apps", &fixture.runtime));
}

#[tokio::test]
async fn publication_recovers_route_that_ran_between_raw_and_cache_incarnations() {
    use crate::conf_mgr::sync_runtime::resource_processor::{GatewayHandler, HandlerContext, HttpRouteHandler};
    use crate::conf_mgr::sync_runtime::workqueue::Workqueue;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    async fn expect_replay(queue: &Workqueue, scheduled: u64) {
        // Cross-resource requeues first enter the delay heap, not `len()`.
        assert_eq!(queue.metrics().delayed_total.load(Ordering::Relaxed), scheduled);
        let item = tokio::time::timeout(Duration::from_secs(2), queue.dequeue())
            .await
            .expect("publication must schedule recovery")
            .expect("queue must remain open");
        assert_eq!(item.key, "apps/route");
        queue.done(&item.key);
    }
    let fixture = Fixture::new("a").await;
    fixture.route("route", json!([{"name":"a"}]));
    let ctx = HandlerContext::new(None, None, Default::default(), 3, 16, fixture.runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let grants_and_count = || {
        let mut route = (*fixture.routes.get("apps/route").unwrap()).clone();
        HttpRouteHandler::default().update_status(&mut route, &ctx, &[]);
        (
            route.spec.resolved_listener_grants.len(),
            fixture
                .runtime
                .attached_route_tracker
                .count_for_listener("apps/a", "http"),
        )
    };
    let first = (*fixture.gateways.get("apps/a").unwrap()).clone();
    handler.after_publish(&first, &ctx).await;
    let queue = fixture.route_processor.workqueue();
    expect_replay(&queue, 1).await;
    assert_eq!(grants_and_count(), (1, 1));

    // Pause publication after committing raw UID2; the dependent runs first.
    let mut recreated = first.clone();
    recreated.metadata.uid = Some("gateway-uid2".into());
    fixture.gateways.upsert("apps/a".into(), Arc::new(recreated.clone()));
    assert_eq!(
        grants_and_count(),
        (0, 1),
        "the new raw Gateway is owned but cannot serve yet"
    );
    fixture.gateway_processor.save(recreated.clone(), None);
    handler.after_publish(&recreated, &ctx).await;
    expect_replay(&queue, 2).await;
    assert_eq!(grants_and_count(), (1, 1));
    for _ in 0..6 {
        handler.after_publish(&recreated, &ctx).await;
        assert_eq!(
            queue.metrics().delayed_total.load(Ordering::Relaxed),
            2,
            "unchanged publication must not schedule another delayed replay"
        );
        assert!(queue.is_empty());
    }

    // A class incarnation changes while Gateway UID/listeners stay identical.
    let mut class = (*fixture.class_raw.get("a").unwrap()).clone();
    class.metadata.uid = Some("class-uid2".into());
    fixture.class_raw.upsert("a".into(), Arc::new(class.clone()));
    assert_eq!(
        grants_and_count(),
        (0, 0),
        "the class incarnation no longer proves ownership"
    );
    assert_eq!(gateway_publication_identity(&recreated, &fixture.runtime), None);
    handler.after_publish(&recreated, &ctx).await;
    expect_replay(&queue, 3).await;
    fixture.classes.save(class, None);
    handler.after_publish(&recreated, &ctx).await;
    expect_replay(&queue, 4).await;
    assert_eq!(grants_and_count(), (1, 1));
    fixture.class_raw.remove("a");
    handler.after_publish(&recreated, &ctx).await;
    expect_replay(&queue, 5).await;
}

#[tokio::test]
async fn every_native_status_family_uses_the_same_class_boundary() {
    let fixture = Fixture::new("a").await;
    for kind in [
        "HTTPRoute",
        "GRPCRoute",
        "TCPRoute",
        "TLSRoute",
        "UDPRoute",
        "EdgionTls",
        "BackendTLSPolicy",
        "EdgionBackendTrafficPolicy",
    ] {
        let ancestors = kind.ends_with("Policy");
        let list = if ancestors { "ancestors" } else { "parents" };
        let reference = if ancestors { "ancestorRef" } else { "parentRef" };
        let convert = |name: &str, message: &str| {
            let mut value = entry(name, message);
            if ancestors {
                let parent = value.as_object_mut().unwrap().remove("parentRef").unwrap();
                value[reference] = parent;
            }
            value
        };
        let mut observed = json!({});
        observed[list] = json!([convert("a", "previous"), convert("b", "foreign")]);
        let mut computed = json!({});
        computed[list] = json!([convert("a", "local"), convert("b", "must not publish")]);
        let resource = json!({"spec":{"parentRefs":[{"name":"a"},{"name":"b"}]}});
        let (local, persisted) =
            native_status_projection(kind, "apps", &resource, &observed, &computed, &fixture.runtime).unwrap();
        assert_eq!(local[list], json!([convert("a", "local")]), "{kind}");
        assert_eq!(
            persisted[list],
            json!([convert("b", "foreign"), convert("a", "local")]),
            "{kind}"
        );
        let (_, cleared) =
            native_status_projection(kind, "apps", &resource, &observed, &json!({}), &fixture.runtime).unwrap();
        assert_eq!(cleared[list], json!([convert("b", "foreign")]), "{kind}");
    }
}

#[tokio::test]
async fn real_http_handler_pipeline_keeps_full_status_and_projects_current_status() {
    use crate::conf_mgr::sync_runtime::resource_processor::{HttpRouteHandler, WorkItemResult};
    let fixture = Fixture::new("a").await;
    let processor = Arc::new(ResourceProcessor::new(
        "HTTPRoute",
        16,
        Arc::new(HttpRouteHandler::new("example.com/controller".into())),
        fixture.runtime.clone(),
    ));
    processor.set_raw_store(fixture.routes.clone());
    fixture.runtime.processor_registry.register(processor.clone());
    let mut foreign = entry("b", "foreign status must stay byte-identical");
    foreign["conditions"][0]["lastTransitionTime"] = json!("2026-09-21T00:00:00Z");
    foreign["conditions"][0]["observedGeneration"] = json!(1);
    let mut route: HTTPRoute = serde_json::from_value(json!({
        "metadata":{"namespace":"apps","name":"route","uid":"route","generation":1,"resourceVersion":"1"},
        "spec":{"parentRefs":[{"name":"a"},{"name":"b"}]},"status":{"parents":[foreign.clone()]}
    }))
    .unwrap();
    for turn in 0..3 {
        fixture.routes.upsert("apps/route".into(), Arc::new(route.clone()));
        let WorkItemResult::Processed {
            obj,
            status_changed,
            persisted_status: Some(persisted),
        } = processor.on_init_apply(route.clone(), None).await
        else {
            panic!("HTTPRoute must be processed");
        };
        assert_eq!(status_changed, turn == 0);
        let parents = obj.spec.current_status.as_ref().unwrap().parents.as_slice();
        assert_eq!(parents.len(), 1);
        assert_eq!(parents[0].parent_ref.name, "a");
        assert_eq!(obj.spec.resolved_listeners.as_ref().unwrap().len(), 1);
        assert_eq!(
            processor
                .get("apps/route")
                .unwrap()
                .spec
                .current_status
                .as_ref()
                .unwrap()
                .parents
                .len(),
            1
        );
        let entries = persisted["parents"].as_array().unwrap();
        assert!(entries.contains(&foreign));
        assert_eq!(entries.len(), 2);
        assert_eq!(serde_json::to_value(&obj.status).unwrap(), persisted);
        route.status = Some(serde_json::from_value(persisted).unwrap());
    }
}

#[tokio::test]
async fn reverse_chain_has_exactly_32_route_dereferences() {
    let fixture = Fixture::new("a").await;
    for index in 0..32 {
        fixture.route(
            &format!("r{index}"),
            if index == 31 {
                json!([{"name":"a"}])
            } else {
                json!([{"name":format!("r{}",index+1),"kind":"HTTPRoute"}])
            },
        );
    }
    let lock = serde_json::from_value(json!({"name":"r0","kind":"HTTPRoute"})).unwrap();
    assert!(attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
    fixture.route("r31", json!([{"name":"r32","kind":"HTTPRoute"}]));
    fixture.route("r32", json!([{"name":"a"}]));
    assert!(!attachment_is_owned(&lock, "HTTPRoute", "apps", &fixture.runtime));
}

#[test]
fn dependency_signature_ignores_echo_order_and_explicit_defaults() {
    let raw = json!({"metadata":{"namespace":"apps","uid":"one","resourceVersion":"1"},
            "spec":{"parentRefs":[{"name":"b"},{"name":"a"}]}});
    let echo = json!({"metadata":{"namespace":"apps","uid":"one","resourceVersion":"2"},
            "status":{"parents":[]},"spec":{"parentRefs":[{"name":"a","namespace":"apps","kind":"Gateway","group":"gateway.networking.k8s.io"},{"name":"b"}]}});
    assert_eq!(
        ownership_dependency_signature("HTTPRoute", &raw),
        ownership_dependency_signature("HTTPRoute", &echo)
    );
    let mut recreated = echo.clone();
    recreated["metadata"]["uid"] = json!("two");
    assert_ne!(
        ownership_dependency_signature("HTTPRoute", &raw),
        ownership_dependency_signature("HTTPRoute", &recreated)
    );
}

#[async_trait::async_trait]
impl ProcessorHandler<k8s_openapi::api::core::v1::Service> for Passthrough {}

#[tokio::test]
async fn policy_ancestor_capacity_pipeline_both_families_recover_from_status_only_release() {
    use crate::conf_mgr::sync_runtime::resource_processor::{
        handlers::{BackendTlsPolicyHandler, EdgionBackendTrafficPolicyHandler},
        ResourceRef,
    };
    use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
    use edgion_resources::{BackendTLSPolicy, EdgionBackendTrafficPolicy, ResourceKind};
    let fixture = Fixture::new("a").await;
    let service_processor = Arc::new(ResourceProcessor::new(
        "Service",
        16,
        Arc::new(Passthrough),
        fixture.runtime.clone(),
    ));
    fixture.runtime.processor_registry.register(service_processor.clone());
    let service: k8s_openapi::api::core::v1::Service = serde_json::from_value(
        json!({"metadata":{"namespace":"apps","name":"backend"},"spec":{"ports":[{"port":443,"name":"https"}]}}),
    )
    .unwrap();
    let service_raw = Arc::new(LocalRawStore::new());
    service_raw.upsert("apps/backend".into(), Arc::new(service.clone()));
    service_processor.set_raw_store(service_raw);
    service_processor.on_init_apply(service, None).await;
    fixture.runtime.service_ref_mgr.add_ref(
        "apps/backend".into(),
        ResourceRef::new(ResourceKind::HTTPRoute, Some("apps".into()), "route".into()),
    );
    fixture
        .runtime
        .gateway_route_index
        .update_route(ResourceKind::HTTPRoute, "apps/route", &[parent("a")], "apps");
    let protected:Vec<_>=(0..16).map(|i|json!({"controllerName":"foreign/controller","ancestorRef":{"name":format!("foreign-{i}")},"conditions":[]})).collect();
    macro_rules! route_processor {
        ($ty:ty, $kind:literal, $handler:ty) => {{
            let route_processor = Arc::new(ResourceProcessor::<$ty>::new($kind,16,Arc::new(<$handler>::new("example.com/controller".into())),fixture.runtime.clone()));
            let route_raw = Arc::new(LocalRawStore::new());
            route_processor.set_raw_store(route_raw.clone());
            fixture.runtime.processor_registry.register(route_processor.clone());
            let route:$ty = serde_json::from_value(json!({"metadata":{"namespace":"apps","name":"route","uid":"route"},"spec":{"parentRefs":[{"name":"a"}],"rules":[{"backendRefs":[{"name":"backend","port":443}]}]}})).unwrap();
            route_raw.upsert("apps/route".into(),Arc::new(route.clone()));
            Box::pin(route_processor.on_init_apply(route.clone(),None)).await;
            assert!(route_processor.get("apps/route").unwrap().spec.current_status.as_ref().unwrap().parents.iter().any(|parent| parent.conditions.iter().any(|c|c.reason=="PolicyAncestorLimit")), "{} must report capacity refusal: {}", $kind, serde_json::to_string(&route_processor.get("apps/route").unwrap()).unwrap());
            (route_processor,route)
        }};
    }
    macro_rules! recover_route {
        ($pair:ident) => {{
            let (route_processor, route) = &$pair;
            let queue = route_processor.workqueue();
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            assert_eq!(queue.len(), 1);
            let item = tokio::time::timeout(std::time::Duration::from_secs(2), queue.dequeue())
                .await
                .unwrap()
                .unwrap();
            Box::pin(route_processor.process_work_item(&item.key, Some(route.clone()), None, item.trigger_chain)).await;
            queue.done(&item.key);
            assert!(!route_processor
                .get("apps/route")
                .unwrap()
                .spec
                .current_status
                .as_ref()
                .unwrap()
                .parents
                .iter()
                .any(|parent| parent.conditions.iter().any(|c| c.reason == "PolicyAncestorLimit")));
        }};
    }
    macro_rules! exercise {
        ($ty:ty,$kind:literal,$handler:expr,$spec:expr) => {{
            let processor=Arc::new(ResourceProcessor::<$ty>::new($kind,16,Arc::new($handler),fixture.runtime.clone()));
            let raw=Arc::new(LocalRawStore::new());
            processor.set_raw_store(raw.clone());
            fixture.runtime.processor_registry.register(processor.clone());
            let mut policy:$ty=serde_json::from_value(json!({"metadata":{"namespace":"apps","name":"policy","uid":"policy","resourceVersion":"one"},"spec":$spec,"status":{"ancestors":protected}})).unwrap();
            raw.upsert("apps/policy".into(),Arc::new(policy.clone()));
            Box::pin(processor.on_init_apply(policy.clone(),None)).await;
            let published=processor.get("apps/policy").unwrap();
            assert_eq!(published.status.as_ref().unwrap().ancestors.len(),16);
            assert!(published.spec.current_status.as_ref().unwrap().ancestors.is_empty());
            assert!(!published.spec.prepared_ancestor_admission.as_ref().unwrap().permits(Some("apps/a")));
            let http = route_processor!(edgion_resources::HTTPRoute,"HTTPRoute",crate::conf_mgr::sync_runtime::resource_processor::handlers::HttpRouteHandler);
            let grpc = route_processor!(edgion_resources::GRPCRoute,"GRPCRoute",crate::conf_mgr::sync_runtime::resource_processor::handlers::GrpcRouteHandler);
            let tcp = route_processor!(edgion_resources::TCPRoute,"TCPRoute",crate::conf_mgr::sync_runtime::resource_processor::handlers::TcpRouteHandler);
            let tls = route_processor!(edgion_resources::TLSRoute,"TLSRoute",crate::conf_mgr::sync_runtime::resource_processor::handlers::TlsRouteHandler);
            let udp = route_processor!(edgion_resources::UDPRoute,"UDPRoute",crate::conf_mgr::sync_runtime::resource_processor::handlers::UdpRouteHandler);
            policy.status.as_mut().unwrap().ancestors.pop();
            policy.metadata.resource_version=Some("two".into());
            raw.upsert("apps/policy".into(),Arc::new(policy.clone()));
            Box::pin(processor.process_work_item("apps/policy",Some(policy.clone()),None,TriggerChain::default())).await;
            let recovered=processor.get("apps/policy").unwrap();
            assert_eq!(recovered.status.as_ref().unwrap().ancestors.len(),16);
            assert_eq!(recovered.spec.current_status.as_ref().unwrap().ancestors.len(),1);
            assert!(recovered.spec.prepared_ancestor_admission.as_ref().unwrap().permits(Some("apps/a")));
            assert!(!recovered.spec.prepared_ancestor_admission.as_ref().unwrap().permits(Some("apps/b")));
            recover_route!(http);
            recover_route!(grpc);
            recover_route!(tcp);
            recover_route!(tls);
            recover_route!(udp);
            // Drain the actual Route -> Policy return edge; unchanged admission must
            // stop there instead of generating another Policy -> Route wave.
            let queue=processor.workqueue();
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            while !queue.is_empty() {
                let item=tokio::time::timeout(std::time::Duration::from_secs(2),queue.dequeue()).await.unwrap().unwrap();
                Box::pin(processor.process_work_item(&item.key,Some(policy.clone()),None,item.trigger_chain)).await;
                queue.done(&item.key);
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            assert!(http.0.workqueue().is_empty());
            assert!(grpc.0.workqueue().is_empty());
            assert!(tcp.0.workqueue().is_empty());
            assert!(tls.0.workqueue().is_empty());
            assert!(udp.0.workqueue().is_empty());

            // Raw settings arrive before policy preparation. Route diagnostics see
            // the generation mismatch, then must recover after same-target publish.
            let mut changed=serde_json::to_value(&policy).unwrap();
            changed["metadata"]["generation"]=json!(2);
            if $kind=="BackendTLSPolicy" { changed["spec"]["validation"]["hostname"]=json!("updated.example"); }
            else { changed["spec"]["connection"]=json!({"connectTimeout":"2s"}); }
            policy=serde_json::from_value(changed).unwrap();
            raw.upsert("apps/policy".into(),Arc::new(policy.clone()));
            Box::pin(http.0.process_work_item("apps/route",Some(http.1.clone()),None,TriggerChain::default())).await;
            assert!(http.0.get("apps/route").unwrap().spec.current_status.as_ref().unwrap().parents.iter().any(|parent|parent.conditions.iter().any(|condition|condition.message.contains("pending publication"))));
            Box::pin(processor.process_work_item("apps/policy",Some(policy.clone()),None,TriggerChain::default())).await;
            recover_route!(http);
            recover_route!(grpc);
            recover_route!(tcp);
            recover_route!(tls);
            recover_route!(udp);
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            while !queue.is_empty() {
                let item=tokio::time::timeout(std::time::Duration::from_secs(2),queue.dequeue()).await.unwrap().unwrap();
                Box::pin(processor.process_work_item(&item.key,Some(policy.clone()),None,item.trigger_chain)).await;
                queue.done(&item.key);
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            assert!(http.0.workqueue().is_empty());
            assert!(grpc.0.workqueue().is_empty());
            assert!(tcp.0.workqueue().is_empty());
            assert!(tls.0.workqueue().is_empty());
            assert!(udp.0.workqueue().is_empty());

        }};
    }
    exercise!(
        BackendTLSPolicy,
        "BackendTLSPolicy",
        BackendTlsPolicyHandler::new("example.com/controller".into()),
        json!({"targetRefs":[{"group":"","kind":"Service","name":"backend"}],"validation":{"hostname":"backend.example","wellKnownCACertificates":"System"}})
    );
    exercise!(
        EdgionBackendTrafficPolicy,
        "EdgionBackendTrafficPolicy",
        EdgionBackendTrafficPolicyHandler::new("example.com/controller".into()),
        json!({"targetRefs":[{"group":"","kind":"Service","name":"backend"}]})
    );
}
