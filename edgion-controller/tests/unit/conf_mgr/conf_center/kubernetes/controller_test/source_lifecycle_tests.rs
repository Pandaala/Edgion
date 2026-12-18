use super::super::ShutdownController;
use super::*;
use crate::conf_mgr::sync_runtime::resource_processor::raw_store::LocalRawStore;
use futures::{FutureExt, StreamExt};
use kube::runtime::watcher::Event;

#[test]
fn gateway_class_reporting_bypasses_labels_without_changing_other_watches() {
    let config = watcher::Config::default().labels("team=blue");
    assert!(cluster_watcher_config("GatewayClass", &config).label_selector.is_none());
    assert_eq!(
        cluster_watcher_config("EdgionGatewayConfig", &config).label_selector,
        Some("team=blue".into())
    );
    assert_eq!(config.label_selector, Some("team=blue".into()));
}

struct GatewayFixtureHandler;
#[async_trait::async_trait]
impl ProcessorHandler<Gateway> for GatewayFixtureHandler {}

fn ns(name: &str) -> Namespace {
    let mut ns = Namespace::default();
    ns.metadata.name = Some(name.into());
    ns
}

async fn eventually(mut predicate: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !predicate() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn actual_startup_respects_endpoint_slice_selection_and_keeps_namespace_gate() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for enabled in [false, true] {
        let namespace_requests = Arc::new(AtomicUsize::new(0));
        let slice_requests = Arc::new(AtomicUsize::new(0));
        let client = Client::new(
            tower::service_fn({
                let namespace_requests = namespace_requests.clone();
                let slice_requests = slice_requests.clone();
                move |request: http::Request<kube::client::Body>| {
                    let path = request.uri().path();
                    if path == "/api/v1/namespaces" {
                        namespace_requests.fetch_add(1, Ordering::SeqCst);
                    } else if path.ends_with("/endpointslices") {
                        slice_requests.fetch_add(1, Ordering::SeqCst);
                    } else {
                        panic!("unexpected startup request: {path}");
                    }
                    futures::future::pending::<Result<http::Response<kube::client::Body>, std::io::Error>>()
                }
            }),
            "default",
        );
        let cancel = CancellationToken::new();
        let tracker = TaskTracker::new();
        let (ready_tx, ready_rx) = watch::channel(false);
        let mut controller = KubernetesController::with_metadata_filter(
            client,
            "edgion.io/test".into(),
            None,
            vec![],
            None,
            MetadataFilterConfig::default(),
            HashSet::new(),
        )
        .unwrap()
        .with_epoch(cancel.clone(), tracker.clone(), Arc::default())
        .with_phases_ready(ready_tx);
        controller.no_watch_kinds = controller
            .all_processor_kinds()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if enabled {
            controller.no_watch_kinds.remove("EndpointSlice");
        }
        let expected = controller.all_processor_kinds();
        assert_eq!(expected, if enabled { vec!["EndpointSlice"] } else { vec![] });
        let runtime = Arc::new(ControllerRuntime::new());
        let (_shutdown, signal) = ShutdownController::new();
        let task = tokio::spawn({
            let runtime = runtime.clone();
            async move { controller.run_controllers(signal, runtime).await }
        });
        eventually(|| {
            namespace_requests.load(Ordering::SeqCst) > 0 && (!enabled || slice_requests.load(Ordering::SeqCst) > 0)
        })
        .await;
        assert_eq!(runtime.processor_registry.all_kinds(), expected);
        assert_eq!(slice_requests.load(Ordering::SeqCst) > 0, enabled);
        assert!(!*ready_rx.borrow(), "Namespace's first snapshot is still pending");
        assert!(!runtime.processor_registry.is_registration_complete());
        assert!(!task.is_finished());
        cancel.cancel();
        assert!(tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        tracker.close();
        tokio::time::timeout(Duration::from_secs(5), tracker.wait())
            .await
            .unwrap();
        assert!(tracker.is_empty());
    }
}

fn selector_gateway() -> Gateway {
    serde_json::from_value(serde_json::json!({
        "metadata": {"name":"gateway", "namespace":"a"},
        "spec": {"gatewayClassName":"edgion", "listeners":[{"name":"http", "port":80,"protocol":"HTTP",
            "allowedRoutes":{"namespaces":{"from":"Selector","selector":{"matchLabels":{"team":"a"}}}}}]}
    }))
    .unwrap()
}

tokio::task_local! {
    static READY_BEFORE_SELECT: watch::Sender<bool>;
}

pub(super) fn publish_ready_before_select(pending_refresh: bool) {
    if pending_refresh {
        let _ = READY_BEFORE_SELECT.try_with(|tx| tx.send_replace(true));
    }
}

#[tokio::test]
async fn namespace_refresh_observes_gateway_ready_after_snapshot() {
    let runtime = Arc::new(ControllerRuntime::new());
    let processor = Arc::new(ResourceProcessor::new(
        "Gateway",
        10,
        Arc::new(GatewayFixtureHandler),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    processor.save(selector_gateway(), None);
    processor.on_init_done();
    let (_shutdown, signal) = ShutdownController::new();
    let (initial, _) = watch::channel(false);
    let (tx, rx) = watch::channel(false);
    let events = [Ok(Event::Init), Ok(Event::InitDone), Ok(Event::Apply(ns("b")))];
    let stream = futures::stream::iter(events).chain(futures::stream::pending());
    let run = run_namespace_stream(stream, signal, runtime, CancellationToken::new(), initial, rx, true);
    // Flip readiness between the refresh decision and select, then leave the stream quiet.
    assert!(READY_BEFORE_SELECT.scope(tx, run).now_or_never().is_none());
    let item = processor.workqueue().dequeue().now_or_never().unwrap().unwrap();
    assert_eq!(item.key, "a/gateway");
    processor.workqueue().done(&item.key);
    assert_eq!(processor.workqueue().depths(), (0, 0, 0));
}

#[tokio::test]
async fn namespace_relist_and_incremental_changes_defer_refresh_until_gateway_bootstrap() {
    let runtime = Arc::new(ControllerRuntime::new());
    let processor = Arc::new(ResourceProcessor::new(
        "Gateway",
        10,
        Arc::new(GatewayFixtureHandler),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    let routes = Arc::new(ResourceProcessor::new(
        "GRPCRoute",
        10,
        Arc::new(GrpcRouteHandler::default()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(routes.clone());
    let http_routes = Arc::new(ResourceProcessor::new(
        "HTTPRoute",
        10,
        Arc::new(HttpRouteHandler::default()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(http_routes.clone());
    let tls = Arc::new(ResourceProcessor::new(
        "EdgionTls",
        10,
        Arc::new(EdgionTlsHandler::default()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(tls.clone());
    let acme = Arc::new(ResourceProcessor::new(
        "EdgionAcme",
        10,
        Arc::new(EdgionAcmeHandler::new()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(acme.clone());
    acme.on_init_done();
    tls.on_init_done();
    let parents = [serde_json::from_value(serde_json::json!({"name":"gateway", "namespace":"a"})).unwrap()];
    for kind in [
        edgion_resources::ResourceKind::HTTPRoute,
        edgion_resources::ResourceKind::GRPCRoute,
        edgion_resources::ResourceKind::EdgionTls,
        edgion_resources::ResourceKind::EdgionAcme,
    ] {
        runtime.gateway_route_index.update_route(kind, "b/route", &parents, "b");
    }
    http_routes.on_init_done();
    routes.on_init_done();
    let gateway = selector_gateway();
    let raw = Arc::new(LocalRawStore::new());
    raw.upsert("a/gateway".into(), Arc::new(gateway.clone()));
    processor.set_raw_store(raw.clone());
    let (shutdown, signal) = ShutdownController::new();
    let cancel = CancellationToken::new();
    let (ready_tx, ready_rx) = watch::channel(false);
    let (gateway_tx, gateway_rx) = watch::channel(false);
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    let stream = futures::stream::unfold(rx, |mut rx| async { rx.recv().await.map(|event| (event, rx)) });
    let task = tokio::spawn(run_namespace_stream(
        stream,
        signal,
        runtime.clone(),
        cancel.clone(),
        ready_tx,
        gateway_rx,
        true,
    ));
    for event in [Event::Init, Event::InitApply(ns("a")), Event::InitDone] {
        tx.send(Ok(event)).await.unwrap();
    }
    eventually(|| *ready_rx.borrow()).await;
    assert!(runtime.namespace_store.get("a").is_some());
    // Relist retains the previous committed map until completion, then removes terminating namespaces.
    let mut terminating = ns("a");
    terminating.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        k8s_openapi::jiff::Timestamp::now(),
    ));
    for event in [
        Event::Init,
        Event::InitApply(terminating),
        Event::InitDone,
        Event::InitDone,
        Event::Apply(ns("b")),
    ] {
        tx.send(Ok(event)).await.unwrap();
    }
    eventually(|| runtime.namespace_store.get("a").is_none() && runtime.namespace_store.get("b").is_some()).await;
    assert!(processor.workqueue().dequeue().now_or_never().is_none());
    // Publish Gateway only after the Namespace changes: an early enumeration would miss it.
    processor.save(gateway.clone(), None);
    processor.on_init_done();
    gateway_tx.send_replace(true);
    let item = tokio::time::timeout(Duration::from_secs(5), processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "a/gateway");
    let item = tokio::time::timeout(Duration::from_secs(5), routes.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "b/route");
    routes.workqueue().done(&item.key);
    let item = tokio::time::timeout(Duration::from_secs(5), http_routes.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "b/route");
    http_routes.workqueue().done(&item.key);
    let item = tokio::time::timeout(Duration::from_secs(5), tls.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "b/route");
    tls.workqueue().done(&item.key);
    // The raw edit has not been published. It can disappear before the
    // Gateway worker runs, so the Namespace event must wake the route itself.
    let mut pending = gateway.clone();
    pending.spec.listeners.as_mut().unwrap()[0].allowed_routes = None;
    raw.upsert("a/gateway".into(), Arc::new(pending));
    tx.send(Ok(Event::Delete(ns("b")))).await.unwrap();
    let item = tokio::time::timeout(Duration::from_secs(5), processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "a/gateway");
    let item = tokio::time::timeout(Duration::from_secs(5), routes.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "b/route");
    routes.workqueue().done(&item.key);
    let item = tokio::time::timeout(Duration::from_secs(5), http_routes.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "b/route");
    http_routes.workqueue().done(&item.key);
    let item = tokio::time::timeout(Duration::from_secs(5), tls.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.key, "b/route");
    tls.workqueue().done(&item.key);
    raw.upsert("a/gateway".into(), Arc::new(gateway));
    assert!(runtime.namespace_store.get("b").is_none());
    shutdown.shutdown();
    task.await.unwrap().unwrap();
    assert_eq!(
        acme.workqueue().depths(),
        (0, 0, 0),
        "HTTP-01 does not use allowedRoutes"
    );
}

#[tokio::test]
async fn namespace_labels_refresh_l4_routes_without_listener_changes() {
    check_namespace_refresh(TcpRouteHandler::default(), "TCP", |route: TCPRoute, allowed| {
        assert_eq!(route.spec.resolved_listener_attachments.is_some(), allowed);
        (
            route.spec.resolved_listeners.unwrap_or_default(),
            route.spec.current_status.unwrap().parents,
        )
    })
    .await;
    check_namespace_refresh(UdpRouteHandler::default(), "UDP", |route: UDPRoute, allowed| {
        assert_eq!(route.spec.resolved_listener_attachments.is_some(), allowed);
        (
            route.spec.resolved_listeners.unwrap_or_default(),
            route.spec.current_status.unwrap().parents,
        )
    })
    .await;
    check_namespace_refresh(TlsRouteHandler::default(), "TLS", |route: TLSRoute, _| {
        let keys = route
            .spec
            .resolved_listeners
            .unwrap_or_default()
            .into_iter()
            .map(|listener| {
                assert_eq!(listener.hostnames, ["app.example.com"]);
                listener.listener_key
            })
            .collect();
        (keys, route.spec.current_status.unwrap().parents)
    })
    .await;
}

async fn check_namespace_refresh<R>(
    handler: impl ProcessorHandler<R> + 'static,
    protocol: &str,
    fields: impl Fn(
        R,
        bool,
    ) -> (
        Vec<edgion_resources::ListenerKey>,
        Vec<edgion_resources::resources::http_route::RouteParentStatus>,
    ),
) where
    R: crate::conf_mgr::sync_runtime::resource_processor::ResourceStatus
        + kube::Resource
        + Clone
        + Debug
        + serde::Serialize,
{
    use serde_json::json;
    let runtime = Arc::new(ControllerRuntime::new());
    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        10,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    let routes = Arc::new(ResourceProcessor::new(
        R::kind_name(),
        10,
        Arc::new(handler),
        runtime.clone(),
    ));
    runtime.processor_registry.register(gateways.clone());
    runtime.processor_registry.register(routes.clone());
    let mut listener = json!({
        "name": "listener", "port": 8080, "protocol": protocol,
        "allowedRoutes": {"namespaces": {"from": "Selector", "selector": {"matchLabels": {"team": "blue"}}}}
    });
    let mut spec = json!({
        "parentRefs": [{"namespace": "a", "name": "gateway"}],
        "rules": [{"backendRefs": [{"name": "backend", "port": 8080}]}]
    });
    if protocol == "TLS" {
        listener["tls"] = json!({"mode":"Passthrough"});
        spec["hostnames"] = json!(["app.example.com"]);
    }
    let gateway: Gateway = serde_json::from_value(json!({
        "metadata": {"namespace": "a", "name": "gateway"},
        "spec": {"gatewayClassName": "test", "listeners": [listener]}
    }))
    .unwrap();
    let route: R = serde_json::from_value(json!({"metadata":{"namespace":"b","name":"route"},"spec":spec})).unwrap();
    let raw = Arc::new(LocalRawStore::new());
    raw.upsert("a/gateway".into(), Arc::new(gateway.clone()));
    gateways.set_raw_store(raw);
    runtime.namespace_store.upsert(ns("b"));
    gateways.on_init_apply(gateway.clone(), None).await;
    routes.on_init_apply(route.clone(), None).await;
    gateways.on_init_done();
    routes.on_init_done();

    let check = |allowed: bool| {
        let (keys, parents) = fields(routes.get("b/route").unwrap(), allowed);
        assert_eq!(keys.len(), usize::from(allowed));
        if allowed {
            assert_eq!(keys[0].0, format!("0.0.0.0:8080/{protocol}"));
        }
        assert_eq!(parents.len(), 1);
        let accepted = parents[0].conditions.iter().find(|c| c.type_ == "Accepted").unwrap();
        assert_eq!(accepted.status, if allowed { "True" } else { "False" });
        assert_eq!(
            runtime
                .attached_route_tracker
                .count_for_listener("a/gateway", "listener"),
            i32::from(allowed)
        );
    };
    check(false);
    let gq = gateways.workqueue();
    let rq = routes.workqueue();
    assert_eq!(rq.depths(), (0, 0, 0));
    for allowed in [true, false, true] {
        let mut namespace = ns("b");
        if allowed {
            namespace.metadata.labels = Some([("team".into(), "blue".into())].into());
        }
        assert!(runtime.namespace_store.upsert(namespace));
        requeue_selector_gateways(runtime.clone()).await;
        // Prove the Namespace refresh queued this Route before Gateway publication can wake it.
        assert_eq!(
            rq.depths(),
            (1, 1, 0),
            "missing direct Namespace refresh for {protocol}"
        );
        let item = rq.dequeue().await.unwrap();
        assert_eq!(item.key, "b/route");
        assert_eq!(gq.depths(), (1, 1, 0));
        let gw = gq.dequeue().await.unwrap();
        gateways
            .process_work_item(&gw.key, Some(gateway.clone()), None, gw.trigger_chain)
            .await;
        gq.done(&gw.key);
        routes
            .process_work_item(&item.key, Some(route.clone()), None, item.trigger_chain)
            .await;
        rq.done(&item.key);
        check(allowed);
        // Count feedback reaches the Gateway once, without cycling back to the Route.
        let gw = tokio::time::timeout(Duration::from_secs(2), gq.dequeue())
            .await
            .unwrap()
            .unwrap();
        gateways
            .process_work_item(&gw.key, Some(gateway.clone()), None, gw.trigger_chain)
            .await;
        gq.done(&gw.key);
        let listeners = gateways.get("a/gateway").unwrap().status.unwrap().listeners.unwrap();
        let listener = listeners.iter().find(|l| l.name == "listener").unwrap();
        assert_eq!(
            listener.attached_routes,
            i32::from(allowed),
            "{protocol} published count"
        );
        assert_eq!(gq.depths(), (0, 0, 0));
        assert_eq!(rq.depths(), (0, 0, 0));
    }
}

#[tokio::test]
async fn namespace_disabled_gateway_needs_no_ready_signal_and_rejects_bad_runtime_identity() {
    for bad_delete in [false, true] {
        let runtime = Arc::new(ControllerRuntime::new());
        let (_shutdown, signal) = ShutdownController::new();
        let (ready_tx, ready_rx) = watch::channel(false);
        let (_gateway_tx, gateway_rx) = watch::channel(false);
        let mut invalid = ns("bad");
        invalid.metadata.namespace = Some("wrong".into());
        let events = vec![
            Ok(Event::Init),
            Ok(Event::InitApply(ns("a"))),
            Ok(Event::InitDone),
            Ok(Event::Apply(ns("b"))),
            Ok(if bad_delete {
                Event::Delete(invalid)
            } else {
                Event::Apply(invalid)
            }),
        ];
        let result = run_namespace_stream(
            futures::stream::iter(events),
            signal,
            runtime.clone(),
            CancellationToken::new(),
            ready_tx,
            gateway_rx,
            false,
        )
        .await;
        assert!(result.is_err());
        assert!(*ready_rx.borrow());
        assert!(runtime.namespace_store.get("b").is_some());
        assert!(runtime.namespace_store.get("bad").is_none());
    }
}

#[tokio::test]
async fn phase_wait_observes_required_child_failure_without_waiting_for_timeout() {
    let mut children = JoinSet::new();
    children.spawn(async { Err(anyhow::anyhow!("source EOF")) });
    let (_shutdown, mut signal) = ShutdownController::new();
    let epoch = super::super::epoch::ResourceEpoch::default();
    let result = wait_phase(
        &epoch,
        &mut children,
        &CancellationToken::new(),
        &mut signal,
        futures::future::pending(),
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("Required child"));
    assert!(!epoch.publish(Arc::new(crate::conf_sync::ConfigSyncServer::new()), || true));
}

#[tokio::test(start_paused = true)]
async fn phase_wait_has_no_inner_deadline() {
    // A slow initial LIST (well past the former 15 s phase constant) must not
    // fail the phase; only the center's cache_ready_deadline_secs bounds startup.
    let mut children: JoinSet<Result<()>> = JoinSet::new();
    children.spawn(futures::future::pending());
    let (_shutdown, mut signal) = ShutdownController::new();
    let result = wait_phase(
        &super::super::epoch::ResourceEpoch::default(),
        &mut children,
        &CancellationToken::new(),
        &mut signal,
        async {
            tokio::time::sleep(Duration::from_secs(600)).await;
            Ok(())
        },
    )
    .await;
    assert!(result.is_ok(), "{result:?}");
}
