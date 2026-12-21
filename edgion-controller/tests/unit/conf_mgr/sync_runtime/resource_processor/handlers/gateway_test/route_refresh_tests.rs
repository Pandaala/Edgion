//! Drive one serial worker per kind through the real Gateway publication and
//! Route processing hooks. No network, status writer, or extra worker runs.

use super::GatewayHandler;
use crate::conf_mgr::sync_runtime::resource_processor::handlers::tls_route::TlsRouteHandler;
use crate::conf_mgr::sync_runtime::resource_processor::{
    HandlerContext, LocalRawStore, ProcessorHandler, ResourceProcessor,
};
use crate::conf_mgr::sync_runtime::workqueue::{WorkItem, Workqueue};
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::{Gateway, TLSRoute};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

const GATEWAY: &str = "apps/gateway";
const ROUTE: &str = "apps/route";

async fn dequeue(queue: &Workqueue) -> WorkItem {
    tokio::time::timeout(Duration::from_secs(1), queue.dequeue())
        .await
        .expect("dependent resource was not queued")
        .expect("queue closed")
}

struct Fixture {
    runtime: Arc<ControllerRuntime>,
    handler: Arc<GatewayHandler>,
    gateways: Arc<ResourceProcessor<Gateway>>,
    raw_gateways: Arc<LocalRawStore<Gateway>>,
    routes: Arc<ResourceProcessor<TLSRoute>>,
    route: TLSRoute,
}

impl Fixture {
    async fn new(gateway: &Gateway, hostnames: &[&str]) -> Self {
        let runtime = Arc::new(ControllerRuntime::default());
        let handler = Arc::new(GatewayHandler::new(None, None));
        let gateways = Arc::new(ResourceProcessor::new("Gateway", 16, handler.clone(), runtime.clone()));
        let raw_gateways = Arc::new(LocalRawStore::new());
        raw_gateways.upsert(GATEWAY.into(), Arc::new(gateway.clone()));
        gateways.set_raw_store(raw_gateways.clone());
        let routes = Arc::new(ResourceProcessor::new(
            "TLSRoute",
            16,
            Arc::new(TlsRouteHandler::default()),
            runtime.clone(),
        ));
        runtime.processor_registry.register(gateways.clone());
        runtime.processor_registry.register(routes.clone());
        let route: TLSRoute = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "apps", "name": "route"},
            "spec": {"parentRefs": [{"name": "gateway"}], "hostnames": hostnames}
        }))
        .unwrap();
        gateways.on_init_apply(gateway.clone(), None).await;
        routes.on_init_apply(route.clone(), None).await;
        gateways.on_init_done();
        routes.on_init_done();
        let fixture = Self {
            runtime,
            handler,
            gateways,
            raw_gateways,
            routes,
            route,
        };
        fixture.process_gateway(Some(gateway.clone()), false).await;
        assert_eq!(
            fixture.route_requeues(),
            0,
            "status feedback must not requeue the route"
        );
        fixture
    }

    fn route_requeues(&self) -> u64 {
        self.routes.workqueue().metrics().delayed_total.load(Ordering::Relaxed)
    }

    async fn process_gateway(&self, source: Option<Gateway>, event: bool) {
        if event {
            if let Some(gateway) = &source {
                self.raw_gateways.upsert(GATEWAY.into(), Arc::new(gateway.clone()));
            } else {
                self.raw_gateways.remove(GATEWAY);
            }
            self.gateways.on_event_key(GATEWAY.into()).await;
        }
        let queue = self.gateways.workqueue();
        let item = dequeue(&queue).await;
        assert_eq!(item.key, GATEWAY);
        self.gateways
            .process_work_item(&item.key, source, None, item.trigger_chain)
            .await;
        queue.done(&item.key);
    }

    async fn update(&self, gateway: Option<Gateway>, counts_changed: bool) {
        let before = self.route_requeues();
        if let Some(gateway) = &gateway {
            // The pre-publication hook must not expose old cached attachments
            // to an independently scheduled Route worker.
            let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, self.runtime.clone());
            self.handler.on_change(gateway, &ctx).await;
            assert_eq!(self.route_requeues(), before);
        }
        self.process_gateway(gateway.clone(), true).await;
        assert_eq!(self.route_requeues(), before + 1);
        assert_eq!(self.gateways.get(GATEWAY).is_some(), gateway.is_some());
        let queue = self.routes.workqueue();
        let item = dequeue(&queue).await;
        assert_eq!(item.key, ROUTE);
        let gateway_queue = self.gateways.workqueue();
        let notifications = gateway_queue.metrics().delayed_total.load(Ordering::Relaxed);
        self.routes
            .process_work_item(&item.key, Some(self.route.clone()), None, item.trigger_chain)
            .await;
        queue.done(&item.key);
        assert_eq!(
            gateway_queue.metrics().delayed_total.load(Ordering::Relaxed) - notifications,
            u64::from(counts_changed),
        );
        if counts_changed {
            self.process_gateway(gateway, false).await;
        }
        assert_eq!(self.route_requeues(), before + 1);
    }

    fn attachments(&self) -> Vec<(String, String, Vec<String>)> {
        self.routes
            .get(ROUTE)
            .unwrap()
            .spec
            .resolved_listeners
            .unwrap_or_default()
            .into_iter()
            .map(|a| (a.listener_name, a.listener_key.0, a.hostnames))
            .collect()
    }
}

fn gateway(listeners: serde_json::Value) -> Gateway {
    serde_json::from_value(serde_json::json!({
        "metadata": {"namespace": "apps", "name": "gateway", "generation": 1},
        "spec": {"gatewayClassName": "test", "listeners": listeners}
    }))
    .unwrap()
}

fn listener(name: &str, hostname: Option<&str>, port: i32) -> serde_json::Value {
    serde_json::json!({"name": name, "hostname": hostname, "port": port, "protocol": "TLS", "tls": {"mode": "Passthrough"}})
}

#[tokio::test]
async fn tcp_status_counts_and_attachments_follow_the_same_gateway_publication() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::{
        GatewayClassHandler, GatewayClassOwnership, TcpRouteHandler,
    };
    use crate::conf_mgr::sync_runtime::resource_processor::status_ownership::KubernetesStatusIdentity;
    use crate::conf_mgr::sync_runtime::resource_processor::RawStore;
    use edgion_resources::{GatewayClass, TCPRoute};
    use serde_json::json;

    for route_first in [true, false] {
        let runtime = Arc::new(ControllerRuntime::default());
        let controller = "edgion.io/gateway-controller";
        runtime.set_status_identity(KubernetesStatusIdentity {
            controller_name: controller.into(),
        });
        let owner = || GatewayClassOwnership::new(controller.into());
        let classes = Arc::new(ResourceProcessor::new(
            "GatewayClass",
            16,
            Arc::new(GatewayClassHandler::new(owner())),
            runtime.clone(),
        ));
        let gateways = Arc::new(ResourceProcessor::new(
            "Gateway",
            16,
            Arc::new(GatewayHandler::new(Some(owner()), None)),
            runtime.clone(),
        ));
        let routes = Arc::new(ResourceProcessor::new(
            "TCPRoute",
            16,
            Arc::new(TcpRouteHandler::default()),
            runtime.clone(),
        ));
        let class_raw = Arc::new(LocalRawStore::new());
        let raw = Arc::new(LocalRawStore::new());
        let route_raw = Arc::new(LocalRawStore::new());
        classes.set_raw_store(class_raw.clone());
        gateways.set_raw_store(raw.clone());
        routes.set_raw_store(route_raw.clone());
        runtime.processor_registry.register(classes.clone());
        runtime.processor_registry.register(gateways.clone());
        runtime.processor_registry.register(routes.clone());
        let class: GatewayClass = serde_json::from_value(json!({
            "metadata":{"name":"test","uid":"class-uid"}, "spec":{"controllerName":controller}
        }))
        .unwrap();
        class_raw.upsert("test".into(), Arc::new(class.clone()));
        classes.on_init_apply(class, None).await;
        let make_gateway = |name: &str, port: i32, from: &str| -> Gateway {
            serde_json::from_value(json!({
                "metadata":{"name":name, "namespace":"apps", "uid":name},
                "spec":{"gatewayClassName":"test","listeners":[{"name":"tcp","protocol":"TCP","port":port,
                    "allowedRoutes":{"namespaces":{"from":from}}}]}
            }))
            .unwrap()
        };
        for (name, port) in [("a", 8080), ("b", 8081)] {
            let gateway = make_gateway(name, port, "All");
            raw.upsert(format!("apps/{name}"), Arc::new(gateway.clone()));
            gateways.on_init_apply(gateway, None).await;
        }
        for (ns, parents) in [("m", vec!["a", "b"]), ("z", vec!["a"])] {
            let parents: Vec<_> = parents
                .into_iter()
                .map(|name| json!({"name":name,"namespace":"apps"}))
                .collect();
            let route: TCPRoute = serde_json::from_value(json!({
                "metadata":{"name":"route","namespace":ns,"uid":ns},
                "spec":{"parentRefs":parents,"rules":[{"backendRefs":[{"name":"backend","port":8080}]}]}
            }))
            .unwrap();
            route_raw.upsert(format!("{ns}/route"), Arc::new(route.clone()));
            routes.on_init_apply(route, None).await;
        }
        routes.on_init_done();
        gateways.on_init_done();
        let gq = gateways.workqueue();
        let rq = routes.workqueue();
        let process_route = async |item: WorkItem| {
            let route = (*route_raw.get(&item.key).unwrap()).clone();
            routes
                .process_work_item(&item.key, Some(route), None, item.trigger_chain)
                .await;
            rq.done(&item.key);
        };
        let drain_gateways = async || {
            let marker = "test/after-feedback";
            assert!(
                gq.enqueue_after(marker.into(), gq.config().default_requeue_delay * 2, Default::default())
                    .await
            );
            loop {
                let item = dequeue(&gq).await;
                if item.key == marker {
                    gq.done(marker);
                    break;
                }
                let gateway = (*raw.get(&item.key).unwrap()).clone();
                gateways
                    .process_work_item(&item.key, Some(gateway), None, item.trigger_chain)
                    .await;
                gq.done(&item.key);
            }
        };
        let edit = async |from: &str| {
            raw.upsert("apps/a".into(), Arc::new(make_gateway("a", 8080, from)));
            gateways.on_event_key("apps/a".into()).await;
        };
        let check = |allowed: bool| {
            let spec = routes.get("m/route").unwrap().spec;
            let parents = spec.current_status.unwrap().parents;
            let attachments = spec.resolved_listener_attachments.unwrap();
            let keys = spec.resolved_listeners.unwrap();
            assert_eq!(parents.len(), 2);
            for (name, port, accepted, count) in
                [("a", 8080, allowed, if allowed { 2 } else { 0 }), ("b", 8081, true, 1)]
            {
                let key = format!("0.0.0.0:{port}/TCP");
                let parent = parents.iter().find(|p| p.parent_ref.name == name).unwrap();
                assert_eq!(
                    parent.conditions.iter().find(|c| c.type_ == "Accepted").unwrap().status,
                    if accepted { "True" } else { "False" },
                    "parent {name}, route_first={route_first}"
                );
                assert_eq!(
                    attachments
                        .iter()
                        .any(|a| a.gateway_name == name && a.listener_key.0 == key),
                    accepted
                );
                assert_eq!(keys.iter().any(|k| k.0 == key), accepted);
                let gateway = gateways.get(&format!("apps/{name}")).unwrap();
                assert_eq!(
                    gateway.spec.current_status.unwrap().listeners.unwrap()[0].attached_routes,
                    count
                );
            }
        };
        drain_gateways().await;
        check(true);
        // A Route wakeup races with two raw edits coalesced into one Gateway dequeue.
        edit("Same").await;
        routes.on_event_key("m/route".into()).await;
        if route_first {
            process_route(dequeue(&rq).await).await;
        }
        edit("All").await;
        drain_gateways().await;
        if !route_first {
            process_route(dequeue(&rq).await).await;
            drain_gateways().await;
        }
        assert!(rq.is_empty() && gq.is_empty());
        check(true);

        // A restriction that actually publishes must withdraw both routes on A only.
        for from in ["Same", "All"] {
            edit(from).await;
            drain_gateways().await;
            for _ in 0..2 {
                process_route(dequeue(&rq).await).await;
            }
            drain_gateways().await;
            assert!(rq.is_empty() && gq.is_empty());
            check(from == "All");
        }

        // A coalesced delete/create can replace the UID with identical listeners.
        // Ownership notifications can wake the Route before Gateway publication.
        let mut replacement = make_gateway("a", 8080, "All");
        replacement.metadata.uid = Some("new-a".into());
        raw.upsert("apps/a".into(), Arc::new(replacement));
        routes.on_event_key("m/route".into()).await;
        process_route(dequeue(&rq).await).await;
        let attachments = routes
            .get("m/route")
            .unwrap()
            .spec
            .resolved_listener_attachments
            .unwrap();
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].gateway_name, "b");
        gateways.on_event_key("apps/a".into()).await;
        drain_gateways().await;
        for _ in 0..2 {
            process_route(dequeue(&rq).await).await;
        }
        drain_gateways().await;
        assert!(rq.is_empty() && gq.is_empty());
        check(true);

        // Both parents depend on the same class. A class replacement can
        // invalidate their ownership before either Gateway is processed.
        classes.on_init_done();
        let mut class = (*class_raw.get("test").unwrap()).clone();
        class.metadata.uid = Some("new-class".into());
        class_raw.upsert("test".into(), Arc::new(class.clone()));
        routes.on_event_key("m/route".into()).await;
        process_route(dequeue(&rq).await).await;
        assert!(routes
            .get("m/route")
            .unwrap()
            .spec
            .resolved_listener_attachments
            .is_none());
        classes.on_event_key("test".into()).await;
        let cq = classes.workqueue();
        let item = dequeue(&cq).await;
        classes
            .process_work_item(&item.key, Some(class), None, item.trigger_chain)
            .await;
        cq.done(&item.key);
        drain_gateways().await;
        for _ in 0..2 {
            process_route(dequeue(&rq).await).await;
        }
        drain_gateways().await;
        assert!(rq.is_empty() && gq.is_empty());
        check(true);
    }
}

#[tokio::test]
async fn http_attached_count_uses_evaluated_gateway() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::HttpRouteHandler;
    check_attached_count(HttpRouteHandler::default(), |r: edgion_resources::HTTPRoute| {
        (r.spec.resolved_listener_grants, r.spec.current_status.unwrap().parents)
    })
    .await;
}

#[tokio::test]
async fn grpc_attached_count_uses_evaluated_gateway() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::GrpcRouteHandler;
    check_attached_count(GrpcRouteHandler::default(), |r: edgion_resources::GRPCRoute| {
        (r.spec.resolved_listener_grants, r.spec.current_status.unwrap().parents)
    })
    .await;
}

async fn check_attached_count<R>(
    handler: impl ProcessorHandler<R> + 'static,
    fields: impl Fn(
        R,
    ) -> (
        Vec<edgion_resources::resources::gateway::RouteListenerGrant>,
        Vec<edgion_resources::resources::http_route::RouteParentStatus>,
    ),
) where
    R: crate::conf_mgr::sync_runtime::resource_processor::ResourceStatus
        + kube::Resource
        + Clone
        + std::fmt::Debug
        + serde::Serialize,
{
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::{
        EdgionPluginsHandler, GatewayClassHandler, GatewayClassOwnership,
    };
    use crate::conf_mgr::sync_runtime::resource_processor::status_ownership::KubernetesStatusIdentity;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, RawStore};
    use edgion_resources::GatewayClass;
    use serde_json::json;

    let runtime = Arc::new(ControllerRuntime::default());
    let controller = "edgion.io/gateway-controller";
    runtime.set_status_identity(KubernetesStatusIdentity {
        controller_name: controller.into(),
    });
    let owner = || GatewayClassOwnership::new(controller.into());
    let classes = Arc::new(ResourceProcessor::new(
        "GatewayClass",
        16,
        Arc::new(GatewayClassHandler::new(owner())),
        runtime.clone(),
    ));
    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(Some(owner()), None)),
        runtime.clone(),
    ));
    let routes = Arc::new(ResourceProcessor::new(
        R::kind_name(),
        16,
        Arc::new(handler),
        runtime.clone(),
    ));
    let class_raw = Arc::new(LocalRawStore::new());
    let raw = Arc::new(LocalRawStore::new());
    let route_raw = Arc::new(LocalRawStore::new());
    classes.set_raw_store(class_raw.clone());
    gateways.set_raw_store(raw.clone());
    routes.set_raw_store(route_raw.clone());
    runtime.processor_registry.register(classes.clone());
    runtime.processor_registry.register(gateways.clone());
    runtime.processor_registry.register(routes.clone());
    let plugins = Arc::new(ResourceProcessor::new(
        "EdgionPlugins",
        16,
        Arc::new(EdgionPluginsHandler::new()),
        runtime.clone(),
    ));
    let plugin: edgion_resources::prelude_resources::EdgionPlugins = serde_json::from_value(json!({
        "metadata":{"name":"filter","namespace":"apps","uid":"filter-uid"}, "spec":{}
    }))
    .unwrap();
    let plugin_raw = Arc::new(LocalRawStore::new());
    plugin_raw.upsert("apps/filter".into(), Arc::new(plugin.clone()));
    plugins.set_raw_store(plugin_raw);
    runtime.processor_registry.register(plugins.clone());
    plugins.on_init_apply(plugin, None).await;
    let class: GatewayClass = serde_json::from_value(json!({
        "metadata": {"name": "test", "uid": "class-uid"}, "spec": {"controllerName": controller}
    }))
    .unwrap();
    class_raw.upsert("test".into(), Arc::new(class.clone()));
    classes.on_init_apply(class, None).await;
    let mut allowed = gateway(json!([
        {"name":"one", "hostname":"one.example.com", "protocol":"HTTP", "port":8080},
        {"name":"two", "hostname":"two.example.com", "protocol":"HTTP", "port":8080}
    ]));
    allowed.metadata.uid = Some("gateway-uid".into());
    let mut restricted = allowed.clone();
    restricted.spec.listeners.as_mut().unwrap()[0].allowed_routes = Some(
        serde_json::from_value(json!({"namespaces":{"from":"Selector","selector":{"matchLabels":{"allow":"yes"}}}}))
            .unwrap(),
    );
    raw.upsert(GATEWAY.into(), Arc::new(allowed.clone()));
    gateways.on_init_apply(allowed.clone(), None).await;
    let mut source = json!({
        "metadata":{"name":"route","namespace":"apps","uid":"route-uid"},
        "spec":{"parentRefs":[{"name":"gateway"}], "rules":[{"backendRefs":[{"name":"backend","port":8080}]}]}
    });
    let single_parent_route: R = serde_json::from_value(source.clone()).unwrap();
    route_raw.upsert(ROUTE.into(), Arc::new(single_parent_route.clone()));
    routes.on_init_apply(single_parent_route.clone(), None).await;
    routes.on_init_done();
    gateways.on_init_done();
    let gq = gateways.workqueue();
    let rq = routes.workqueue();
    let process_gateway = async |item: WorkItem| {
        assert_eq!(item.key, GATEWAY);
        let source = raw.get(GATEWAY).unwrap();
        gateways
            .process_work_item(&item.key, Some((*source).clone()), None, item.trigger_chain)
            .await;
        gq.done(&item.key);
    };
    let process_route = async |item: WorkItem| {
        assert_eq!(item.key, ROUTE);
        let current = route_raw.get(ROUTE).unwrap();
        routes
            .process_work_item(&item.key, Some((*current).clone()), None, item.trigger_chain)
            .await;
        rq.done(&item.key);
    };
    let assert_publication = |accepted: &str, names: &[&str], expected_counts: [i32; 2], parent_count: usize| {
        let (grants, parents) = fields(routes.get(ROUTE).unwrap());
        assert_eq!(parents.len(), parent_count);
        let parent = parents.iter().find(|p| p.parent_ref.port != Some(9000)).unwrap();
        assert_eq!(parent.parent_ref.name, "gateway");
        assert!(parent
            .conditions
            .iter()
            .any(|c| c.type_ == "Accepted" && c.status == accepted));
        assert_eq!(
            grants
                .iter()
                .map(|g| g.attachment.listener_name.as_str())
                .collect::<Vec<_>>(),
            names
        );
        assert!(grants
            .iter()
            .all(|g| g.policy_digest.is_some() && g.attachment.listener_key.0 == "0.0.0.0:8080/HTTP"));
        let listeners = gateways.get(GATEWAY).unwrap().status.unwrap().listeners.unwrap();
        assert_eq!(
            listeners
                .iter()
                .map(|l| (l.name.as_str(), l.attached_routes))
                .collect::<Vec<_>>(),
            [("one", expected_counts[0]), ("two", expected_counts[1])]
        );
    };
    process_gateway(dequeue(&gq).await).await;
    assert_publication("True", &["one", "two"], [1, 1], 1);

    let valid_rule = source["spec"]["rules"][0].clone();
    let invalid_rule = json!({"filters":[{"type":"ExtensionRef"}]});
    let mut header_rule = valid_rule.clone();
    header_rule["matches"] = json!([{"headers":[{"name":"x-mode","type":"RegularExpression","value":"^ok$"}]}]);
    let mut bad_regex = header_rule.clone();
    bad_regex["matches"][0]["headers"][0]["value"] = json!("[");
    let mut repaired_filter = invalid_rule.clone();
    repaired_filter["filters"][0]["extensionRef"] = json!({"group":"edgion.io","kind":"EdgionPlugins","name":"filter"});
    source["spec"]["parentRefs"] = json!([{"name":"gateway","port":8080}, {"name":"gateway","port":9000}]);
    let mut previous_counts = [1, 1];
    for (rules, accepted_reason, partial, counts) in [
        (json!([header_rule, invalid_rule]), "Accepted", true, [1, 1]),
        (json!([bad_regex, invalid_rule]), "Invalid", false, [0, 0]),
        (json!([header_rule, invalid_rule]), "Accepted", true, [1, 1]),
        (json!([header_rule, repaired_filter]), "Accepted", false, [1, 1]),
        (json!([invalid_rule]), "UnsupportedValue", false, [0, 0]),
        (json!([valid_rule]), "Accepted", false, [1, 1]),
    ] {
        source["spec"]["rules"] = rules;
        let (_, prior_parents) = fields(routes.get(ROUTE).unwrap());
        source["status"] = json!({"parents": prior_parents});
        route_raw.upsert(ROUTE.into(), Arc::new(serde_json::from_value(source.clone()).unwrap()));
        routes.on_event_key(ROUTE.into()).await;
        let notifications = gq.metrics().delayed_total.load(Ordering::Relaxed);
        process_route(dequeue(&rq).await).await;
        let counts_changed = counts != previous_counts;
        assert_eq!(
            gq.metrics().delayed_total.load(Ordering::Relaxed) - notifications,
            u64::from(counts_changed),
        );
        if counts_changed {
            process_gateway(dequeue(&gq).await).await;
        }
        previous_counts = counts;
        let accepted = accepted_reason == "Accepted";
        let names: &[&str] = if accepted { &["one", "two"] } else { &[] };
        assert_publication(if accepted { "True" } else { "False" }, names, counts, 2);
        let (_, parents) = fields(routes.get(ROUTE).unwrap());
        assert!(parents.iter().any(|p| p.parent_ref.port == Some(8080)));
        assert!(parents.iter().any(|p| p.parent_ref.port == Some(9000)));
        for parent in parents {
            let accepted = parent.conditions.iter().find(|c| c.type_ == "Accepted").unwrap();
            let diagnostic = parent.conditions.iter().find(|c| c.type_ == "PartiallyInvalid");
            if parent.parent_ref.port == Some(9000) {
                assert_eq!(accepted.status, "False");
                assert_eq!(accepted.reason, "NoMatchingParent");
                assert!(diagnostic.is_none());
                continue;
            }
            assert_eq!(accepted.reason, accepted_reason);
            if accepted_reason == "Invalid" {
                assert!(accepted
                    .message
                    .contains("spec.rules[0].matches[0].headers (name x-mode)"));
            }
            if partial {
                let diagnostic = diagnostic.unwrap();
                assert_eq!(diagnostic.status, "True");
                assert!(diagnostic.message.starts_with("Dropped Rule"));
                assert!(diagnostic.message.contains("[1]"));
            } else {
                assert!(diagnostic.is_none());
            }
        }
    }
    let before = rq.metrics().delayed_total.load(Ordering::Relaxed);

    raw.upsert(GATEWAY.into(), Arc::new(restricted.clone()));
    gateways.on_event_key(GATEWAY.into()).await;
    routes.on_event_key(ROUTE.into()).await;
    process_route(dequeue(&rq).await).await;
    raw.upsert(GATEWAY.into(), Arc::new(allowed.clone()));
    gateways.on_event_key(GATEWAY.into()).await;
    // Drain immediate and delayed Gateway feedback without touching the Route.
    let marker = "test/end-of-feedback";
    assert!(
        gq.enqueue_after(marker.into(), gq.config().default_requeue_delay * 2, Default::default())
            .await
    );
    loop {
        let item = dequeue(&gq).await;
        if item.key == marker {
            break;
        }
        process_gateway(item).await;
    }
    assert_eq!(rq.metrics().delayed_total.load(Ordering::Relaxed), before);
    assert!(rq.is_empty() && gq.is_empty());
    assert_publication("True", &["one", "two"], [1, 1], 2);

    // Publishing the restriction now requeues the Route and removes only "one".
    raw.upsert(GATEWAY.into(), Arc::new(restricted));
    gateways.on_event_key(GATEWAY.into()).await;
    process_gateway(dequeue(&gq).await).await;
    process_route(dequeue(&rq).await).await;
    process_gateway(dequeue(&gq).await).await;
    assert_publication("True", &["two"], [0, 1], 2);

    // Controller inputs outside Kubernetes admission can contain duplicate
    // parentRefs. Changing the spelling preserves the same listener count.
    source["spec"]["parentRefs"] = json!([{"name":"gateway"},{"name":"gateway"}]);
    route_raw.upsert(ROUTE.into(), Arc::new(serde_json::from_value(source).unwrap()));
    routes.on_event_key(ROUTE.into()).await;
    let notifications = gq.metrics().delayed_total.load(Ordering::Relaxed);
    process_route(dequeue(&rq).await).await;
    assert_eq!(gq.metrics().delayed_total.load(Ordering::Relaxed), notifications);
    assert_publication("True", &["two"], [0, 1], 1);

    raw.upsert(GATEWAY.into(), Arc::new(allowed.clone()));
    gateways.on_event_key(GATEWAY.into()).await;
    process_gateway(dequeue(&gq).await).await;
    process_route(dequeue(&rq).await).await;
    process_gateway(dequeue(&gq).await).await;
    assert_publication("True", &["one", "two"], [1, 1], 1);

    // Restore the original, single-parent Route before introducing a new listener.
    route_raw.upsert(ROUTE.into(), Arc::new(single_parent_route));
    routes.on_event_key(ROUTE.into()).await;
    let notifications = gq.metrics().delayed_total.load(Ordering::Relaxed);
    process_route(dequeue(&rq).await).await;
    assert_eq!(gq.metrics().delayed_total.load(Ordering::Relaxed), notifications);

    let server = rcgen::generate_simple_self_signed(vec!["server.example.com".into()]).unwrap();
    let serving_secret = k8s_openapi::api::core::v1::Secret {
        metadata: kube::api::ObjectMeta {
            namespace: Some("apps".into()),
            name: Some("server".into()),
            ..Default::default()
        },
        type_: Some("kubernetes.io/tls".into()),
        data: Some(
            [
                (
                    "tls.crt".into(),
                    k8s_openapi::ByteString(server.cert.pem().into_bytes()),
                ),
                (
                    "tls.key".into(),
                    k8s_openapi::ByteString(server.signing_key.serialize_pem().into_bytes()),
                ),
            ]
            .into(),
        ),
        ..Default::default()
    };
    runtime
        .secret_store
        .update([("apps/server".into(), serving_secret)].into(), &Default::default());
    allowed.spec.listeners = Some(
        serde_json::from_value(json!([{
            "name":"client-auth", "protocol":"HTTPS", "port":8443,
            "tls":{"mode":"Terminate","certificateRefs":[{"name":"server"}]}
        }]))
        .unwrap(),
    );
    allowed.spec.tls = Some(serde_json::from_value(json!({
        "frontend":{"default":{"validation":{"caCertificateRefs":[{"group":"","kind":"ConfigMap","name":"missing-ca"}]}}}
    })).unwrap());
    raw.upsert(GATEWAY.into(), Arc::new(allowed));
    gateways.on_event_key(GATEWAY.into()).await;
    process_gateway(dequeue(&gq).await).await;

    let assert_rejected_listener_count = |expected| {
        let listeners = gateways.get(GATEWAY).unwrap().status.unwrap().listeners.unwrap();
        assert_eq!(listeners.len(), 1);
        let listener = &listeners[0];
        assert_eq!(listener.name, "client-auth");
        assert!(listener
            .conditions
            .iter()
            .any(|c| c.type_ == "Accepted" && c.status == "False" && c.reason == "NoValidCACertificate"));
        assert_eq!(listener.attached_routes, expected);
    };
    assert_rejected_listener_count(0);
    process_route(dequeue(&rq).await).await;
    process_gateway(dequeue(&gq).await).await;
    let (_, parents) = fields(routes.get(ROUTE).unwrap());
    assert_eq!(parents.len(), 1);
    assert_eq!(parents[0].parent_ref.name, "gateway");
    assert!(parents[0]
        .conditions
        .iter()
        .any(|c| c.type_ == "Accepted" && c.status == "True"));
    assert_rejected_listener_count(1);
}

#[tokio::test]
async fn equivalent_gateway_parents_use_one_evaluation_per_route() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::{
        GatewayClassHandler, GatewayClassOwnership, GrpcRouteHandler, HttpRouteHandler,
    };
    use crate::conf_mgr::sync_runtime::resource_processor::status_ownership::KubernetesStatusIdentity;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, RawStore};
    use crate::conf_sync::ServerCache;
    use edgion_common::conf_sync::traits::{CacheEventDispatch, ResourceChange};
    use edgion_resources::{GRPCRoute, GatewayClass, HTTPRoute};
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    struct GatewayOwnershipRead {
        cache: Arc<ServerCache<Gateway>>,
        restricted: Arc<Gateway>,
        reads: AtomicUsize,
    }
    impl RawStore<Gateway> for GatewayOwnershipRead {
        fn get(&self, key: &str) -> Option<Arc<Gateway>> {
            assert_eq!(key, GATEWAY);
            // serving_gateway has already read the publication when it checks the raw UID.
            if self.reads.fetch_add(1, Ordering::Relaxed) == 0 {
                self.cache
                    .apply_change(ResourceChange::EventUpdate, (*self.restricted).clone(), None);
            }
            Some(self.restricted.clone())
        }

        fn snapshot(&self) -> Vec<Arc<Gateway>> {
            vec![self.restricted.clone()]
        }
    }

    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let controller = "edgion.io/gateway-controller";
    runtime.set_status_identity(KubernetesStatusIdentity {
        controller_name: controller.into(),
    });
    let classes = Arc::new(ResourceProcessor::new(
        "GatewayClass",
        16,
        Arc::new(GatewayClassHandler::new(GatewayClassOwnership::new(controller.into()))),
        runtime.clone(),
    ));
    let class: GatewayClass = serde_json::from_value(json!({
        "metadata":{"name":"test","uid":"class-uid"}, "spec":{"controllerName":controller}
    }))
    .unwrap();
    let class_raw = Arc::new(LocalRawStore::new());
    class_raw.upsert("test".into(), Arc::new(class.clone()));
    classes.set_raw_store(class_raw);
    classes.on_init_apply(class, None).await;
    runtime.processor_registry.register(classes);

    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    runtime.processor_registry.register(gateways.clone());
    let mut allowed = gateway(json!([{"name":"web","protocol":"HTTP","port":8080}]));
    allowed.metadata.uid = Some("gateway-uid".into());
    let mut restricted = allowed.clone();
    restricted.spec.listeners.as_mut().unwrap()[0].allowed_routes = Some(
        serde_json::from_value(json!({"namespaces":{"from":"Selector","selector":{"matchLabels":{"allow":"yes"}}}}))
            .unwrap(),
    );
    let store = Arc::new(GatewayOwnershipRead {
        cache: gateways.cache(),
        restricted: Arc::new(restricted),
        reads: AtomicUsize::new(0),
    });
    gateways.set_raw_store(store.clone());

    let source = json!({
        "metadata":{"name":"route","namespace":"apps"},
        "spec":{"parentRefs":[{"name":"gateway"},{"name":"gateway"},{"name":"gateway","namespace":"apps"}],
                "rules":[{"backendRefs":[{"name":"backend","port":8080}]}]}
    });
    let mut http: HTTPRoute = serde_json::from_value(source.clone()).unwrap();
    let mut grpc: GRPCRoute = serde_json::from_value(source).unwrap();
    for http_route in [true, false] {
        store
            .cache
            .apply_change(ResourceChange::EventUpdate, allowed.clone(), None);
        store.reads.store(0, Ordering::Relaxed);
        for (reads, accepted, count) in [(1, "True", 1), (2, "False", 0)] {
            let (parents, grants) = if http_route {
                HttpRouteHandler::default().update_status(&mut http, &ctx, &[]);
                (
                    &http.status.as_ref().unwrap().parents,
                    &http.spec.resolved_listener_grants,
                )
            } else {
                GrpcRouteHandler::default().update_status(&mut grpc, &ctx, &[]);
                (
                    &grpc.status.as_ref().unwrap().parents,
                    &grpc.spec.resolved_listener_grants,
                )
            };
            assert_eq!(store.reads.load(Ordering::Relaxed), reads);
            assert_eq!(parents.len(), 1);
            assert!(parents[0].parent_ref.namespace.is_none());
            assert_eq!(
                parents[0]
                    .conditions
                    .iter()
                    .find(|c| c.type_ == "Accepted")
                    .unwrap()
                    .status,
                accepted
            );
            assert_eq!(
                grants
                    .iter()
                    .map(|g| g.attachment.listener_name.as_str())
                    .collect::<Vec<_>>(),
                if count == 1 { vec!["web"] } else { vec![] }
            );
            assert_eq!(runtime.attached_route_tracker.count_for_listener(GATEWAY, "web"), count);
        }
    }
}

#[tokio::test]
async fn route_grants_share_namespace_labels_across_parents_and_refresh_on_next_update() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::{GrpcRouteHandler, HttpRouteHandler};
    use crate::conf_mgr::sync_runtime::resource_processor::RawStore;
    use edgion_resources::{GRPCRoute, HTTPRoute};
    use k8s_openapi::api::core::v1::Namespace;
    use serde_json::json;
    use std::sync::Weak;

    struct SecondParent {
        gateway: Arc<Gateway>,
        runtime: Weak<ControllerRuntime>,
        next_namespace: Namespace,
    }
    impl RawStore<Gateway> for SecondParent {
        fn get(&self, key: &str) -> Option<Arc<Gateway>> {
            assert_eq!(key, "apps/second");
            self.runtime
                .upgrade()
                .unwrap()
                .namespace_store
                .upsert(self.next_namespace.clone());
            Some(self.gateway.clone())
        }

        fn snapshot(&self) -> Vec<Arc<Gateway>> {
            vec![self.gateway.clone()]
        }
    }

    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    runtime.processor_registry.register(gateways.clone());
    let listeners = ["blue", "red"].map(|color| {
        json!({
            "name":color, "protocol":"HTTP", "port":8080, "hostname":format!("{color}.example.com"),
            "allowedRoutes":{"namespaces":{"from":"Selector","selector":{"matchLabels":{"team":color}}}}
        })
    });
    let first = gateway(json!(listeners));
    let mut second = first.clone();
    second.metadata.name = Some("second".into());
    gateways.save(first, None);
    let second = Arc::new(second);

    let source = json!({
        "metadata":{"name":"route","namespace":"tenant"},
        "spec":{"parentRefs":[{"name":"gateway","namespace":"apps"},{"name":"second","namespace":"apps"}],
                "rules":[{"backendRefs":[{"name":"backend","port":8080}]}]}
    });
    let namespace = |team: &str| -> Namespace {
        serde_json::from_value(json!({"metadata":{"name":"tenant","labels":{"team":team}}})).unwrap()
    };
    for http_route in [true, false] {
        let mut http: HTTPRoute = serde_json::from_value(source.clone()).unwrap();
        let mut grpc: GRPCRoute = serde_json::from_value(source.clone()).unwrap();
        for (initial, updated) in [(None, "blue"), (Some("blue"), "red"), (Some("red"), "blue")] {
            if let Some(color) = initial {
                runtime.namespace_store.upsert(namespace(color));
            } else {
                runtime.namespace_store.remove("tenant");
            }
            // The first parent is published. Looking up the second parent changes
            // the Namespace after the first parent's selectors have been evaluated.
            gateways.set_raw_store(Arc::new(SecondParent {
                runtime: Arc::downgrade(&runtime),
                gateway: second.clone(),
                next_namespace: namespace(updated),
            }));
            for expected in [initial, Some(updated)] {
                let grants = if http_route {
                    HttpRouteHandler::default().update_status(&mut http, &ctx, &[]);
                    &http.spec.resolved_listener_grants
                } else {
                    GrpcRouteHandler::default().update_status(&mut grpc, &ctx, &[]);
                    &grpc.spec.resolved_listener_grants
                };
                let actual: Vec<_> = grants
                    .iter()
                    .map(|g| (g.attachment.gateway_name.as_str(), g.attachment.listener_name.as_str()))
                    .collect();
                let expected: Vec<_> = expected
                    .into_iter()
                    .flat_map(|color| [("gateway", color), ("second", color)])
                    .collect();
                assert_eq!(actual, expected);
            }
        }
    }
}

#[tokio::test]
async fn http_routes_converge_after_concurrent_gateway_publication() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::HttpRouteHandler;
    check_gateway_publication(
        HttpRouteHandler::default(),
        "HTTP",
        serde_json::json!([{"filters": [{"type": "RequestRedirect", "requestRedirect": {"scheme": "https"}}]}]),
        |route: edgion_resources::HTTPRoute| {
            (
                route.spec.resolved_listeners,
                route.spec.current_status.map(|s| s.parents).unwrap_or_default(),
            )
        },
    )
    .await;
}

#[tokio::test]
async fn grpc_routes_converge_after_concurrent_gateway_publication() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::GrpcRouteHandler;
    check_gateway_publication(
        GrpcRouteHandler::default(),
        "HTTP",
        serde_json::json!([{"backendRefs": [{"name": "backend", "port": 8080}]}]),
        |route: edgion_resources::GRPCRoute| {
            (
                route.spec.resolved_listeners,
                route.spec.current_status.map(|s| s.parents).unwrap_or_default(),
            )
        },
    )
    .await;
}

#[tokio::test]
async fn tcp_routes_converge_after_concurrent_gateway_publication() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::TcpRouteHandler;
    check_gateway_publication(
        TcpRouteHandler::default(),
        "TCP",
        serde_json::json!([{"backendRefs": [{"name": "backend", "port": 8080}]}]),
        |route: edgion_resources::TCPRoute| {
            check_l4_attachment(
                route.spec.resolved_listener_attachments.as_deref(),
                route.spec.resolved_listeners.is_some(),
                "TCP",
            );
            (
                route.spec.resolved_listeners,
                route.spec.current_status.map(|s| s.parents).unwrap_or_default(),
            )
        },
    )
    .await;
}

#[tokio::test]
async fn udp_routes_converge_after_concurrent_gateway_publication() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::UdpRouteHandler;
    check_gateway_publication(
        UdpRouteHandler::default(),
        "UDP",
        serde_json::json!([{"backendRefs": [{"name": "backend", "port": 8080}]}]),
        |route: edgion_resources::UDPRoute| {
            check_l4_attachment(
                route.spec.resolved_listener_attachments.as_deref(),
                route.spec.resolved_listeners.is_some(),
                "UDP",
            );
            (
                route.spec.resolved_listeners,
                route.spec.current_status.map(|s| s.parents).unwrap_or_default(),
            )
        },
    )
    .await;
}

fn check_l4_attachment(
    attachments: Option<&[edgion_resources::RouteListenerAttachment]>,
    resolved: bool,
    protocol: &str,
) {
    if !resolved {
        assert!(attachments.is_none());
        return;
    }
    let [attachment] = attachments.unwrap() else {
        panic!("expected exactly one L4 attachment");
    };
    assert_eq!(attachment.gateway_namespace, "apps");
    assert_eq!(attachment.gateway_name, "gateway");
    assert_eq!(attachment.listener_name, "listener");
    assert_eq!(attachment.listener_key.0, format!("0.0.0.0:8080/{protocol}"));
}

async fn check_gateway_publication<R>(
    handler: impl ProcessorHandler<R> + 'static,
    protocol: &str,
    rules: serde_json::Value,
    fields: impl Fn(
        R,
    ) -> (
        Option<Vec<edgion_resources::ListenerKey>>,
        Vec<edgion_resources::resources::http_route::RouteParentStatus>,
    ),
) where
    R: crate::conf_mgr::sync_runtime::resource_processor::ResourceStatus
        + kube::Resource
        + Clone
        + std::fmt::Debug
        + serde::Serialize,
{
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ProcessResult, RawStore};
    use edgion_resources::ResourceKind;
    use std::sync::atomic::AtomicBool;

    struct MissingGateway {
        runtime: std::sync::Weak<ControllerRuntime>,
        kind: ResourceKind,
        read: AtomicBool,
    }
    impl RawStore<Gateway> for MissingGateway {
        fn get(&self, key: &str) -> Option<Arc<Gateway>> {
            assert_eq!(key, GATEWAY);
            let runtime = self.runtime.upgrade().unwrap();
            assert!(
                runtime
                    .gateway_route_index
                    .get_routes_for_gateway(key)
                    .contains(&(self.kind, "apps/second".into())),
                "the second route must subscribe before its first Gateway read"
            );
            self.read.store(true, Ordering::Relaxed);
            None
        }

        fn snapshot(&self) -> Vec<Arc<Gateway>> {
            Vec::new()
        }
    }

    let runtime = Arc::new(ControllerRuntime::default());
    let handler = Arc::new(handler);
    let routes = Arc::new(ResourceProcessor::new(
        R::kind_name(),
        16,
        handler.clone(),
        runtime.clone(),
    ));
    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    runtime.processor_registry.register(routes.clone());
    runtime.processor_registry.register(gateways.clone());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let gateway = gateway(serde_json::json!([{"name": "listener", "port": 8080, "protocol": protocol}]));
    let route_with_parent = |name: &str, parent: &str| -> R {
        serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "apps", "name": name},
            "spec": {
                "parentRefs": [{"name": parent, "sectionName": "listener"}],
                "rules": rules
            }
        }))
        .unwrap()
    };
    let route = |name: &str| route_with_parent(name, "gateway");
    routes.on_init_done();
    gateways.on_init_done();

    // One route has finished its first pass. Pause the other between the real
    // parse and on_change hooks so publication lands inside the missed-wakeup window.
    routes.on_event_key("apps/first".into()).await;
    let rq = routes.workqueue();
    let first = dequeue(&rq).await;
    routes
        .process_work_item(&first.key, Some(route("first")), None, first.trigger_chain)
        .await;
    rq.done(&first.key);
    assert!(fields(routes.get(&first.key).unwrap()).0.is_none());
    let missing = Arc::new(MissingGateway {
        runtime: Arc::downgrade(&runtime),
        kind: R::resource_kind(),
        read: AtomicBool::new(false),
    });
    gateways.set_raw_store(missing.clone());
    let ProcessResult::Continue(mut second) = handler.parse(route("second"), &ctx).await else {
        panic!("expected the second route to be publishable");
    };
    // TCP derives the attachment alongside parent status, after subscribing in parse.
    handler.update_status(&mut second, &ctx, &[]);
    assert!(missing.read.load(Ordering::Relaxed));
    assert!(fields(second.clone()).0.is_none());
    let gq = gateways.workqueue();
    assert_eq!(gq.metrics().delayed_total.load(Ordering::Relaxed), 0);
    gateways.on_event_key(GATEWAY.into()).await;
    let publish = dequeue(&gq).await;
    assert_eq!(publish.key, GATEWAY);
    let raw = Arc::new(LocalRawStore::new());
    raw.upsert(GATEWAY.into(), Arc::new(gateway.clone()));
    gateways.set_raw_store(raw);
    gateways
        .process_work_item(&publish.key, Some(gateway.clone()), None, publish.trigger_chain)
        .await;
    gq.done(&publish.key);
    handler.on_change(&second, &ctx).await;

    // Only consume dependency work from here. Both sources must converge even
    // if no external event ever touches them again.
    assert_eq!(gq.metrics().delayed_total.load(Ordering::Relaxed), 0);
    assert_eq!(
        rq.metrics().delayed_total.load(Ordering::Relaxed),
        2,
        "both routes must be requeued"
    );
    let mut refreshed = Vec::new();
    for _ in 0..2 {
        let item = dequeue(&rq).await;
        let name = item.key.strip_prefix("apps/").unwrap();
        routes
            .process_work_item(&item.key, Some(route(name)), None, item.trigger_chain)
            .await;
        rq.done(&item.key);
        refreshed.push(item.key);
    }
    refreshed.sort();
    assert_eq!(refreshed, ["apps/first", "apps/second"]);
    // A marker scheduled after the final Route worker's feedback crosses the
    // same delay heap. Every earlier Gateway notification must precede it.
    let marker = "test/end-of-feedback";
    let marker_delay = gq.config().default_requeue_delay * 2;
    assert!(gq.enqueue_after(marker.into(), marker_delay, Default::default()).await);
    loop {
        let feedback = dequeue(&gq).await;
        if feedback.key == marker {
            break;
        }
        assert_eq!(feedback.key, GATEWAY);
        gateways
            .process_work_item(&feedback.key, Some(gateway.clone()), None, feedback.trigger_chain)
            .await;
        gq.done(&feedback.key);
    }
    for key in refreshed {
        let (listeners, parents) = fields(routes.get(&key).unwrap());
        assert_eq!(parents.len(), 1);
        let parent = &parents[0];
        assert_eq!(parent.parent_ref.name, "gateway");
        assert_eq!(parent.parent_ref.section_name.as_deref(), Some("listener"));
        assert!(parent
            .conditions
            .iter()
            .any(|c| c.type_ == "Accepted" && c.status == "True"));
        let listeners = listeners.unwrap();
        assert_eq!(listeners.len(), 1);
        assert_eq!(listeners[0].0, format!("0.0.0.0:8080/{protocol}"));
    }
    assert_eq!(
        runtime.attached_route_tracker.count_for_listener(GATEWAY, "listener"),
        2
    );
    assert_eq!(rq.metrics().delayed_total.load(Ordering::Relaxed), 2);
    assert!(rq.is_empty() && gq.is_empty());

    // During reparenting the old edge survives parse, then on_change removes
    // it and queues the old Gateway after the attachment count has changed.
    let moved = route_with_parent("second", "replacement");
    let notifications = gq.metrics().delayed_total.load(Ordering::Relaxed);
    let errors = handler.validate(&moved, &ctx);
    let ProcessResult::Continue(mut moved) = handler.parse(moved, &ctx).await else {
        panic!("expected a publishable route");
    };
    let indexed = |key: &str| {
        runtime
            .gateway_route_index
            .get_routes_for_gateway(key)
            .contains(&(R::resource_kind(), "apps/second".into()))
    };
    assert!(indexed(GATEWAY) && indexed("apps/replacement"));
    assert_eq!(
        runtime.attached_route_tracker.count_for_listener(GATEWAY, "listener"),
        2
    );
    handler.update_status(&mut moved, &ctx, &errors);
    assert_eq!(
        runtime.attached_route_tracker.count_for_listener(GATEWAY, "listener"),
        1
    );
    assert!(indexed(GATEWAY));
    assert_eq!(gq.metrics().delayed_total.load(Ordering::Relaxed), notifications);
    handler.on_change(&moved, &ctx).await;
    assert!(!indexed(GATEWAY) && indexed("apps/replacement"));
    assert_eq!(gq.metrics().delayed_total.load(Ordering::Relaxed), notifications + 1);
    let item = dequeue(&gq).await;
    assert_eq!(item.key, GATEWAY, "only the old Gateway has a count to refresh");
    gq.done(&item.key);
}

#[tokio::test]
async fn listener_identity_refreshes_after_publish_and_unpublish() {
    let mut gateway = gateway(serde_json::json!([
        listener("named", Some("a.example.com"), 8443),
        listener("open", None, 8443)
    ]));
    let fixture = Fixture::new(&gateway, &["b.example.com"]).await;
    assert_eq!(
        fixture.attachments(),
        [("open".into(), "0.0.0.0:8443/TLS".into(), vec!["b.example.com".into()])]
    );

    gateway.spec.listeners.as_mut().unwrap()[1].name = "renamed".into();
    fixture.update(Some(gateway.clone()), true).await;
    assert_eq!(fixture.attachments()[0].0, "renamed");

    let listeners = gateway.spec.listeners.as_mut().unwrap();
    listeners[1].hostname = listeners[0].hostname.take();
    fixture.update(Some(gateway.clone()), true).await;
    assert_eq!(
        fixture.attachments(),
        [("named".into(), "0.0.0.0:8443/TLS".into(), vec!["b.example.com".into()])]
    );

    let count = fixture.route_requeues();
    gateway.metadata.generation = Some(2);
    gateway.metadata.resource_version = Some("99".into());
    fixture.process_gateway(Some(gateway.clone()), true).await;
    assert_eq!(
        fixture.route_requeues(),
        count,
        "metadata/status updates must not schedule TLSRoute"
    );

    fixture.update(None, true).await;
    assert!(
        fixture.attachments().is_empty(),
        "deleted Gateway must lose attachments before recreation"
    );
    fixture.update(Some(gateway), true).await;
    assert_eq!(fixture.attachments()[0].0, "named");
}

#[tokio::test]
async fn hostname_exchange_across_existing_ports_refreshes_each_attachment() {
    let mut gateway = gateway(serde_json::json!([
        listener("a", Some("a.example.com"), 8443),
        listener("b", Some("b.example.com"), 9443)
    ]));
    let fixture = Fixture::new(&gateway, &["a.example.com", "b.example.com"]).await;
    let listeners = gateway.spec.listeners.as_mut().unwrap();
    listeners[0].hostname = Some("b.example.com".into());
    listeners[1].hostname = Some("a.example.com".into());
    fixture.update(Some(gateway), false).await;
    assert_eq!(
        fixture.attachments(),
        [
            ("a".into(), "0.0.0.0:8443/TLS".into(), vec!["b.example.com".into()]),
            ("b".into(), "0.0.0.0:9443/TLS".into(), vec!["a.example.com".into()]),
        ]
    );
}

#[tokio::test]
async fn parent_edges_precede_gateway_reads_and_old_counts_clear_before_requeue() {
    use crate::conf_mgr::sync_runtime::resource_processor::RawStore;
    use edgion_resources::ResourceKind;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicBool;

    struct ReadBarrierStore {
        runtime: std::sync::Weak<ControllerRuntime>,
        values: HashMap<String, Arc<Gateway>>,
        queue: Arc<Workqueue>,
        checked_new_parent: AtomicBool,
    }
    impl RawStore<Gateway> for ReadBarrierStore {
        fn get(&self, key: &str) -> Option<Arc<Gateway>> {
            let gateway = self.values.get(key)?;
            let runtime = self.runtime.upgrade().unwrap();
            assert!(
                runtime
                    .gateway_route_index
                    .get_routes_for_gateway(key)
                    .contains(&(ResourceKind::TLSRoute, ROUTE.into())),
                "dependency must precede Gateway lookup"
            );
            if key == "apps/new" && !self.checked_new_parent.swap(true, Ordering::Relaxed) {
                assert_eq!(runtime.attached_route_tracker.count_for_listener("apps/old", "tls"), 1);
                assert_eq!(runtime.gateway_route_index.get_routes_for_gateway("apps/old").len(), 1);
                assert_eq!(
                    self.queue.metrics().delayed_total.load(Ordering::Relaxed),
                    1,
                    "dropped parent must not be scheduled before status replaces its count"
                );
            }
            Some(gateway.clone())
        }
        fn snapshot(&self) -> Vec<Arc<Gateway>> {
            self.values.values().cloned().collect()
        }
    }

    let runtime = Arc::new(ControllerRuntime::default());
    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    let routes = Arc::new(ResourceProcessor::new(
        "TLSRoute",
        16,
        Arc::new(TlsRouteHandler::default()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(gateways.clone());
    runtime.processor_registry.register(routes.clone());
    let values = ["old", "new"]
        .into_iter()
        .map(|name| {
            let mut gateway = gateway(serde_json::json!([listener("tls", None, 8443)]));
            gateway.metadata.name = Some(name.into());
            (format!("apps/{name}"), Arc::new(gateway))
        })
        .collect();
    let raw = Arc::new(ReadBarrierStore {
        runtime: Arc::downgrade(&runtime),
        values,
        queue: gateways.workqueue(),
        checked_new_parent: AtomicBool::new(false),
    });
    gateways.set_raw_store(raw.clone());
    let mut route: TLSRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"namespace": "apps", "name": "route", "uid": "first"},
        "spec": {"parentRefs": [{"name": "old"}], "hostnames": ["a.example.com"]}
    }))
    .unwrap();
    routes.on_init_apply(route.clone(), None).await;
    routes.on_init_done();
    let queued = dequeue(&gateways.workqueue()).await;
    assert_eq!(queued.key, "apps/old");
    gateways.workqueue().done(&queued.key);

    // Model delete/create coalescing: the apply path sees a new UID and parent,
    // without an intervening on_delete to clean the prior generation's edges.
    route.metadata.uid = Some("second".into());
    route.spec.parent_refs.as_mut().unwrap()[0].name = "new".into();
    routes.on_event_key(ROUTE.into()).await;
    let queued = dequeue(&routes.workqueue()).await;
    routes
        .process_work_item(&queued.key, Some(route), None, queued.trigger_chain)
        .await;
    routes.workqueue().done(&queued.key);
    assert!(raw.checked_new_parent.load(Ordering::Relaxed));
    assert!(runtime
        .gateway_route_index
        .get_routes_for_gateway("apps/old")
        .is_empty());
    assert_eq!(runtime.gateway_route_index.get_routes_for_gateway("apps/new").len(), 1);
    assert_eq!(runtime.attached_route_tracker.count_for_listener("apps/old", "tls"), 0);
    assert_eq!(runtime.attached_route_tracker.count_for_listener("apps/new", "tls"), 1);
    let mut requeued = Vec::new();
    for _ in 0..2 {
        let queued = dequeue(&gateways.workqueue()).await;
        requeued.push(queued.key.clone());
        gateways.workqueue().done(&queued.key);
    }
    requeued.sort();
    assert_eq!(requeued, ["apps/new", "apps/old"]);
}

#[tokio::test]
async fn beta_gateway_conversion_keeps_route_requeues_on_invalid_and_corrected_updates() {
    let beta = |unsupported: bool| {
        let mut source = serde_json::json!({
            "apiVersion": "gateway.networking.k8s.io/v1beta1", "kind": "Gateway",
            "metadata": {"namespace": "apps", "name": "gateway", "generation": 1},
            "spec": {"gatewayClassName": "test",
                "listeners": [listener("tls", None, 8443)]}
        });
        if unsupported {
            source["spec"]["infrastructure"] = serde_json::json!({"labels": {"team": "web"}});
        }
        let beta: edgion_resources::GatewayBeta = serde_json::from_value(source).unwrap();
        Gateway::from(beta)
    };
    let fixture = Fixture::new(&beta(false), &["api.example.com"]).await;
    assert_eq!(fixture.attachments().len(), 1);
    fixture.update(Some(beta(true)), false).await;
    assert!(fixture.attachments().is_empty());
    assert!(fixture.gateways.get(GATEWAY).unwrap().spec.listeners.is_none());
    fixture.update(Some(beta(false)), false).await;
    assert_eq!(fixture.attachments().len(), 1);
    assert_eq!(fixture.route_requeues(), 2);
}

#[tokio::test]
async fn invalid_listener_port_withdraws_route_attachment_and_recovers_through_queue() {
    let mut source = gateway(serde_json::json!([listener("tls", None, 8443)]));
    let fixture = Fixture::new(&source, &["example.com"]).await;
    assert_eq!(fixture.attachments()[0].1, "0.0.0.0:8443/TLS");
    source.spec.listeners.as_mut().unwrap()[0].port = 65537;
    fixture.update(Some(source.clone()), false).await;
    assert!(fixture.attachments().is_empty());
    assert!(fixture.gateways.get(GATEWAY).unwrap().spec.listeners.is_none());
    assert_eq!(fixture.runtime.listener_port_manager.stats().1, 0);
    source.spec.listeners.as_mut().unwrap()[0].port = 8443;
    fixture.update(Some(source), false).await;
    assert_eq!(fixture.attachments()[0].1, "0.0.0.0:8443/TLS");
    assert_eq!(fixture.runtime.listener_port_manager.stats().1, 1);
}
