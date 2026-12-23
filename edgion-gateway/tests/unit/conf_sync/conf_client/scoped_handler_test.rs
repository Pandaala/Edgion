use super::*;

#[test]
fn scoped_http_route_relist_retires_only_the_pending_delete() {
    use crate::conf_sync::cache_client::ClientCache;
    use crate::routes::http::routes_mgr::GlobalHttpRouteManagers;
    use edgion_common::conf_sync::traits::ResourceChange;
    use edgion_resources::ListenerKey;

    let listener = ListenerKey::new("127.0.0.1:19378".parse().unwrap(), "HTTP");
    let route = |name: &str| -> HTTPRoute {
        crate::test_current_status::from_value(serde_json::json!({
            "kind":"HTTPRoute", "apiVersion":"gateway.networking.k8s.io/v1",
            "metadata":{"namespace":"relist","name":name},
            "spec":{"resolvedStatusController":"edgion.io/gateway-controller",
                "parentRefs":[{"name":"edge"}], "resolvedListeners":[listener],
                "resolvedListenerGrants":[crate::test_current_status::listener_grant(
                    "relist", "edge", "http", listener.clone())],
                "rules":[{"matches":[{"path":{"type":"Exact","value":format!("/{name}")}}],
                          "backendRefs":[{"name":name,"port":80}]}]}
        }))
        .unwrap()
    };
    for scope in [None, Some("relist/edge".to_owned())] {
        let registry = Arc::new(SharedScopeRegistry::default());
        registry.set_active(true);
        let managers = Arc::new(GlobalHttpRouteManagers::new());
        let manager = managers.get_or_create_listener_manager(&listener);
        let cache = ClientCache::new("test".into(), "scoped-relist".into());
        cache
            .cache_data
            .write()
            .set_conf_processor_for_test(ScopedHandler::wrap(Box::new(managers), scope, registry));
        let relist = |version| {
            cache.reset(vec![route("products"), route("weather")], version);
            let table = manager.load_route_table();
            let rules = &table.catch_all_routes.as_ref().unwrap().route_rules_list;
            ["relist/products", "relist/weather"].map(|key| {
                let unit = rules.iter().find(|unit| unit.resource_key == key).unwrap();
                unit.plugin_runtime.cache_identity()
            })
        };
        let before = relist(1);
        cache
            .cache_data
            .write()
            .add_compress_event("relist/products".into(), ResourceChange::EventDelete);
        let after = relist(2);
        assert_ne!(after[0], before[0]);
        assert_eq!(after[1], before[1]);
        assert_eq!(relist(3), after);
    }
}

struct RecordingHandler(Arc<RwLock<HashMap<String, Arc<TCPRoute>>>>);

impl ConfHandler<TCPRoute> for RecordingHandler {
    fn full_set(&self, data: &HashMap<String, Arc<TCPRoute>>) {
        *self.0.write() = data.clone();
    }

    fn partial_update(
        &self,
        add: HashMap<String, Arc<TCPRoute>>,
        update: HashMap<String, Arc<TCPRoute>>,
        remove: HashSet<String>,
    ) {
        let mut current = self.0.write();
        for key in remove {
            current.remove(&key);
        }
        current.extend(add);
        current.extend(update);
    }
}

#[test]
fn shared_scope_change_reprojects_existing_l4_route() {
    let route: TCPRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "shared", "namespace": "routes"},
        "spec": {
            "parentRefs": [{"name": "edge-a", "namespace": "infra"}, {"name": "edge-b", "namespace": "infra"}],
            "resolvedListeners": ["0.0.0.0:80/TCP", "0.0.0.0:81/TCP"],
            "resolvedListenerAttachments": [
                {"gatewayNamespace": "infra", "gatewayName": "edge-a", "listenerName": "tcp-a", "listenerKey": "0.0.0.0:80/TCP"},
                {"gatewayNamespace": "infra", "gatewayName": "edge-b", "listenerName": "tcp-b", "listenerKey": "0.0.0.0:81/TCP"}
            ]
        }
    })).unwrap();
    let shared = Arc::new(SharedScopeRegistry::default());
    let recorded = Arc::new(RwLock::new(HashMap::new()));
    let handler = ScopedHandler::wrap(
        Box::new(RecordingHandler(Arc::clone(&recorded))),
        None,
        Arc::clone(&shared),
    );
    handler.full_set(&HashMap::from([("routes/shared".into(), Arc::new(route))]));
    assert_eq!(
        recorded.read()["routes/shared"]
            .spec
            .resolved_listener_attachments
            .as_ref()
            .unwrap()
            .len(),
        2
    );
    shared.replace(HashSet::from(["infra/edge-a".into()]));
    assert_eq!(
        recorded.read()["routes/shared"]
            .spec
            .resolved_listeners
            .as_ref()
            .unwrap(),
        &vec![edgion_resources::ListenerKey("0.0.0.0:81/TCP".into())]
    );
    shared.replace(HashSet::from(["infra/edge-a".into(), "infra/edge-b".into()]));
    assert!(recorded.read().is_empty());
    shared.replace(HashSet::new());
    assert_eq!(
        recorded.read()["routes/shared"]
            .spec
            .resolved_listener_attachments
            .as_ref()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn dedicated_scope_withdraws_routes_when_gateway_uid_is_replaced() {
    let route: TCPRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge-route", "namespace": "routes"},
        "spec": {
            "parentRefs": [{"name": "edge", "namespace": "infra"}],
            "resolvedListeners": ["0.0.0.0:80/TCP"],
            "resolvedListenerAttachments": [
                {"gatewayNamespace": "infra", "gatewayName": "edge", "listenerName": "tcp", "listenerKey": "0.0.0.0:80/TCP"}
            ]
        }
    })).unwrap();
    let registry = Arc::new(SharedScopeRegistry::default());
    let recorded = Arc::new(RwLock::new(HashMap::new()));
    let handler = ScopedHandler::wrap(
        Box::new(RecordingHandler(Arc::clone(&recorded))),
        Some("infra/edge".into()),
        Arc::clone(&registry),
    );
    handler.full_set(&HashMap::from([("routes/edge-route".into(), Arc::new(route))]));
    assert!(recorded.read().is_empty());
    registry.set_active(true);
    assert!(recorded.read().contains_key("routes/edge-route"));
    registry.set_active(false);
    assert!(recorded.read().is_empty());
}

#[test]
fn tcp_route_projection_keeps_only_owned_attachment() {
    let route: TCPRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "shared", "namespace": "routes"},
        "spec": {
            "parentRefs": [
                {"name": "edge-a", "namespace": "infra"},
                {"name": "edge-b", "namespace": "infra"}
            ],
            "resolvedListeners": ["0.0.0.0:80/TCP", "0.0.0.0:81/TCP"],
            "resolvedListenerAttachments": [
                {"gatewayNamespace": "infra", "gatewayName": "edge-a", "listenerName": "tcp-a", "listenerKey": "0.0.0.0:80/TCP"},
                {"gatewayNamespace": "infra", "gatewayName": "edge-b", "listenerName": "tcp-b", "listenerKey": "0.0.0.0:81/TCP"}
            ]
        }
    }))
    .unwrap();
    let scoped = route.project_for_gateway("infra/edge-a").unwrap();
    assert_eq!(scoped.spec.parent_refs.unwrap().len(), 1);
    assert_eq!(
        scoped.spec.resolved_listeners.unwrap(),
        vec![edgion_resources::ListenerKey("0.0.0.0:80/TCP".into())]
    );
    assert_eq!(scoped.spec.resolved_listener_attachments.unwrap().len(), 1);
    assert!(route.project_for_gateway("infra/missing").is_none());
}

#[test]
fn tls_route_projection_trims_other_gateway_listener() {
    let route: TLSRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "shared", "namespace": "routes"},
        "spec": {
            "parentRefs": [
                {"name": "edge-a", "namespace": "infra"},
                {"name": "edge-b", "namespace": "infra"}
            ],
            "hostnames": ["example.com"],
            "resolvedListeners": [
                {"gatewayNamespace": "infra", "gatewayName": "edge-a", "listenerName": "tls", "listenerKey": "0.0.0.0:443/TLS", "hostnames": ["example.com"]},
                {"gatewayNamespace": "infra", "gatewayName": "edge-b", "listenerName": "tls", "listenerKey": "0.0.0.0:443/TLS", "hostnames": ["example.com"]}
            ]
        }
    }))
    .unwrap();
    let scoped = route.project_for_gateway("infra/edge-b").unwrap();
    let listener = &scoped.spec.resolved_listeners.unwrap()[0];
    assert_eq!(listener.gateway_name, "edge-b");
}

#[test]
fn process_locator_controls_real_http_and_l4_parent_projection() {
    for (namespace, name, accepted) in [
        ("infra", "edge", true),
        ("Infra_Name", "Edge-1", true),
        (" infra ", " edge ", true),
        ("café", "π", true),
        ("", "edge", false),
        ("infra", "", false),
        ("infra", "edge/extra", false),
    ] {
        let scope = format!("{namespace}/{name}");
        let input = serde_json::json!({
            "metadata": {"name":"route", "namespace":"routes"},
            "spec": {
                "parentRefs": [{"name":name, "namespace":namespace}],
                "resolvedListeners": ["0.0.0.0:80/TCP"],
                "resolvedListenerAttachments": [{"gatewayNamespace":namespace,"gatewayName":name,"listenerName":"tcp","listenerKey":"0.0.0.0:80/TCP"}]
            }
        });
        let http: HTTPRoute = serde_json::from_value(input.clone()).unwrap();
        let tcp: TCPRoute = serde_json::from_value(input).unwrap();
        assert_eq!(http.project_for_gateway(&scope).is_some(), accepted, "HTTP {scope}");
        assert_eq!(tcp.project_for_gateway(&scope).is_some(), accepted, "TCP {scope}");
        if accepted {
            assert!(http.project_for_gateway(&format!("{namespace}/other")).is_none());
            assert!(tcp.project_for_gateway(&format!("{namespace}/other")).is_none());
        }
    }
}

#[test]
fn process_locator_controls_edgion_tls_parent_projection_without_changing_parent_defaults() {
    for (namespace, name, accepted) in [
        ("infra", "edge", true),
        ("", "edge", false),
        ("infra", "", false),
        ("infra", "edge/extra", false),
    ] {
        let tls: EdgionTls = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"certificate", "namespace":namespace},
            "spec":{
                "hosts":["example.com"], "secretRef":{"name":"certificate"},
                "parentRefs":[{"name":name}],
                "resolvedListenerAttachments":[{
                    "gatewayNamespace":namespace,"gatewayName":name,"listenerName":"https","listenerKey":"0.0.0.0:443/HTTPS"
                }]
            }
        })).unwrap();
        let scope = format!("{namespace}/{name}");
        assert_eq!(tls.project_for_gateway(&scope).is_some(), accepted);
        if accepted {
            for (group, kind) in [(Some("core"), None), (None, Some("Service"))] {
                let mut wrong = tls.clone();
                let parent = &mut wrong.spec.parent_refs.as_mut().unwrap()[0];
                parent.group = group.map(str::to_owned);
                parent.kind = kind.map(str::to_owned);
                assert!(wrong.project_for_gateway(&scope).is_none());
            }
        }
    }
}

#[test]
fn dedicated_delegation_tracks_uid_and_rejects_mixed_parents_before_projection() {
    use crate::routes::http::routes_mgr::GlobalHttpRouteManagers;
    use crate::routes::GlobalGrpcRouteManagers;
    use edgion_resources::resources::route_delegation::{key_for, DelegationTarget, DelegationTargetName};
    use edgion_resources::ResourceMeta;
    use serde_json::json;

    macro_rules! verify {
        ($kind:ident, $manager:ident, $matcher:expr) => {{
            let mut child: $kind = crate::test_current_status::from_value(json!({
                "apiVersion":"gateway.networking.k8s.io/v1", "kind":stringify!($kind),
                "metadata":{"namespace":"default","name":"child"},
                "spec":{"resolvedStatusController":"edgion.io/gateway-controller",
                    "parentRefs":[{"kind":stringify!($kind),"name":"parent"}],
                    "rules":[{"matches":[$matcher],"backendRefs":[{"name":"svc","port":80}]}]}
            })).unwrap();
            let key = key_for(RouteKindName::$kind, "default", "parent", &DelegationTarget {
                ns: "default".into(), name: DelegationTargetName::Named("child".into()),
            });
            child.spec.resolved_delegation_keys = vec![key.clone()];
            child.pre_parse();
            let mut mixed = child.clone();
            mixed.spec.parent_refs.as_mut().unwrap().push(serde_json::from_value(json!({"name":"gw"})).unwrap());
            assert!(mixed.project_for_shared(&HashSet::from(["default/gw".into()])).is_none());
            assert!(mixed.project_for_gateway("default/gw").is_none());
            let mut unrelated = child.clone();
            unrelated.spec.parent_refs = Some(vec![serde_json::from_value(json!({"name":"other"})).unwrap()]);
            assert!(unrelated.project_for_gateway("default/gw").is_none());

            let registry = Arc::new(SharedScopeRegistry::default());
            let mgr = Arc::new($manager::new());
            let handler = ScopedHandler::wrap(Box::new(mgr.clone()), Some("default/gw".into()), registry.clone());
            let data = HashMap::from([(child.key_name(),Arc::new(child))]);
            handler.full_set(&data);
            assert_eq!(mgr.delegation_slots().len(),0);
            registry.set_active(true);
            let loaded = || mgr.delegation_slots().get_or_create(&key).load().is_some();
            assert!(loaded());
            handler.partial_update(HashMap::new(),HashMap::from([(mixed.key_name(), Arc::new(mixed))]),HashSet::new());
            assert!(!loaded());
            handler.partial_update(data.clone(),HashMap::new(),HashSet::new());
            assert!(loaded());
            registry.set_active(false);
            assert!(!loaded());
            handler.partial_update(HashMap::new(),data,HashSet::new());
            assert!(!loaded());
            registry.set_active(true);
            assert!(loaded());
        }}
    }
    verify!(
        HTTPRoute,
        GlobalHttpRouteManagers,
        json!({"path":{"type":"PathPrefix","value":"/items"}})
    );
    verify!(GRPCRoute, GlobalGrpcRouteManagers, json!({"method":{"method":"Get"}}));
}
