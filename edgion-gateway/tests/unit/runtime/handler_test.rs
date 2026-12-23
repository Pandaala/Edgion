use super::*;
use crate::runtime::store::get_listener_gateway_info_store;
use edgion_resources::{ListenerKey, ResourceMeta};

#[tokio::test]
async fn tcp_multi_parent_selection_requires_the_exact_attachment() {
    use crate::plugins::publication::global_publisher;
    use crate::plugins::stream::connection_filter_bridge::resolve_route_owner_scope;
    use edgion_resources::TCPRoute;
    use serde_json::json;

    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "tcp_multi_parent_selection_requires_the_exact_attachment",
        "EDGION_TCP_MULTI_PARENT_CHILD",
        "tcp",
        || async {
            let handler = GatewayHandler::new();
            let managers = get_global_tcp_route_managers();
            let publisher = global_publisher();
            publisher.replace_gateway_classes(HashMap::from([(
                "ready".into(),
                Arc::new(
                    serde_json::from_value(json!({
                        "metadata":{"name":"ready"}, "spec":{"controllerName":"edgion.io/gateway-controller"}
                    }))
                    .unwrap(),
                ),
            )]));
            let p = ListenerKey::new("0.0.0.0:9150".parse().unwrap(), "TCP");
            let q = ListenerKey::new("0.0.0.0:9151".parse().unwrap(), "TCP");
            let gateway = |name: &str| {
                let mut gw: Gateway = crate::test_current_status::from_value(json!({
                    "metadata":{"namespace":"infra","name":name},
                    "spec":{"gatewayClassName":"ready","listeners":[
                        {"name":"p","port":9150,"protocol":"TCP","allowedRoutes":{"namespaces":{
                            "from":"Selector","selector":{"matchLabels":{"team":"z"}}}}},
                        {"name":"q","port":9151,"protocol":"TCP","allowedRoutes":{"namespaces":{"from":"All"}}}
                    ]}
                }))
                .unwrap();
                if name != "a" {
                    let listeners = gw.spec.listeners.as_mut().unwrap();
                    listeners[0].allowed_routes =
                        Some(serde_json::from_value(json!({"namespaces":{"from":"All"}})).unwrap());
                    listeners[1].protocol = "HTTP".into();
                    listeners[1].port = 9150;
                    for listener in gw.spec.current_status.as_mut().unwrap().listeners.as_mut().unwrap() {
                        listener.conditions[0].type_ = "Conflicted".into();
                        listener.conditions[0].reason = "ProtocolConflict".into();
                    }
                }
                (gw.key_name(), Arc::new(gw))
            };
            let attachment = |gateway: &str, name: &str, key: &ListenerKey| {
                json!({
                    "gatewayNamespace":"infra","gatewayName":gateway,"listenerName":name,"listenerKey":key
                })
            };
            let route = |ns: &str, name: &str, gw: &str, grant: bool| {
                let mut parents = vec![json!({"namespace":"infra","name":gw,"sectionName":"p"})];
                let mut attachments = vec![attachment(gw, "p", &p)];
                let mut keys = vec![&p];
                if ns == "m" {
                    parents.push(json!({"namespace":"infra","name":"a"}));
                    attachments.push(attachment("a", "q", &q));
                    keys.push(&q);
                    if grant {
                        attachments.push(attachment("a", "p", &p));
                    }
                }
                let route: TCPRoute = crate::test_current_status::from_value(json!({
                    "kind":"TCPRoute","metadata":{"namespace":ns,"name":name},
                    "spec":{"resolvedStatusController":"edgion.io/gateway-controller",
                        "parentRefs":parents,"resolvedListeners":keys,"resolvedListenerAttachments":attachments,
                        "rules":[{"backendRefs":[{"name":name,"port":80}]}]}
                }))
                .unwrap();
                (route.key_name(), Arc::new(route))
            };
            let check = |key: &ListenerKey, section: &str, expected: Option<(&str, &str)>| {
                let bound = managers.get_or_create_listener_manager(key);
                let selected = bound.load_route_table().match_route();
                let Some((ns, name)) = expected else {
                    assert!(selected.is_none());
                    return;
                };
                let (unit, position) = selected.unwrap();
                assert_eq!(unit.key_name(), format!("{ns}/{name}"));
                let view = publisher.snapshot();
                let (owner, scope) = resolve_route_owner_scope(
                    &view,
                    key,
                    std::slice::from_ref(&unit.accepted_attachments()[position].parent),
                    "",
                    ns,
                    "TCPRoute",
                )
                .unwrap();
                assert_eq!(owner.gateway_key(), "infra/a");
                assert_eq!(owner.listener_name.as_deref(), Some(section));
                assert!(Arc::ptr_eq(&scope, &view.gateway("infra/a").unwrap().scope));
                assert_eq!(unit.select_backend().unwrap().service().unwrap().name(), name);
            };
            for routes_first in [false, true] {
                let gateways = HashMap::from([gateway("a"), gateway("b"), gateway("c")]);
                let routes = HashMap::from([
                    route("a", "only", "c", false),
                    route("m", "multi", "b", false),
                    route("z", "good", "a", false),
                ]);
                if routes_first {
                    managers.full_set(&routes);
                    handler.full_set(&gateways);
                } else {
                    handler.full_set(&gateways);
                    managers.full_set(&routes);
                }
                check(&p, "p", Some(("z", "good")));
                check(&q, "q", Some(("m", "multi")));
                managers.partial_update(HashMap::new(), HashMap::new(), HashSet::from(["z/good".into()]));
                check(&p, "p", None);
                // Only the attachment changes. Both physical keys and accepted parents stay present.
                for grant in [true, false] {
                    managers.partial_update(
                        HashMap::new(),
                        HashMap::from([route("m", "multi", "b", grant)]),
                        HashSet::new(),
                    );
                    check(&p, "p", grant.then_some(("m", "multi")));
                    check(&q, "q", Some(("m", "multi")));
                }
                // Recreate the serving Gateway and the only eligible P route in both orders.
                handler.partial_update(HashMap::new(), HashMap::new(), HashSet::from(["infra/a".into()]));
                let add_gateway =
                    || handler.partial_update(HashMap::from([gateway("a")]), HashMap::new(), HashSet::new());
                let add_route = || {
                    managers.partial_update(
                        HashMap::from([route("z", "good", "a", false)]),
                        HashMap::new(),
                        HashSet::new(),
                    )
                };
                if routes_first {
                    add_route();
                    check(&q, "q", None);
                    add_gateway();
                } else {
                    add_gateway();
                    check(&q, "q", Some(("m", "multi")));
                    add_route();
                }
                check(&p, "p", Some(("z", "good")));
                check(&q, "q", Some(("m", "multi")));
                managers.full_set(&HashMap::new());
                handler.full_set(&HashMap::new());
            }
        },
    )
    .await;
}

fn tcp_owner_route(name: &str, gateway: &str, key: &ListenerKey) -> (String, Arc<edgion_resources::TCPRoute>) {
    let route: edgion_resources::TCPRoute = crate::test_current_status::from_value(serde_json::json!({
        "kind":"TCPRoute", "metadata":{"namespace":"default","name":name},
        "spec":{"resolvedStatusController":"edgion.io/gateway-controller",
            "parentRefs":[{"name":gateway,"sectionName":"tcp","port":9140}],
            "resolvedListenerAttachments":[{"gatewayNamespace":"default","gatewayName":gateway,"listenerName":"tcp","listenerKey":key}],
            "resolvedListeners":[key], "rules":[{"backendRefs":[{"name":gateway,"port":80}]}]}
    }))
    .unwrap();
    (route.key_name(), Arc::new(route))
}

#[tokio::test]
async fn tcp_pending_owner_waits_for_gateway_admission_after_config_arrives() {
    use crate::plugins::publication::global_publisher;
    use crate::plugins::stream::connection_filter_bridge::resolve_route_owner_scope;
    use serde_json::json;

    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "tcp_pending_owner_waits_for_gateway_admission_after_config_arrives",
        "EDGION_TCP_PENDING_OWNER_CHILD",
        "tcp",
        || async {
            let handler = GatewayHandler::new();
            let managers = get_global_tcp_route_managers();
            let publisher = global_publisher();
            let key = ListenerKey::new("0.0.0.0:9140".parse().unwrap(), "TCP");
            let gateway = |name: &str, pending: bool| {
                let mut gw: Gateway = crate::test_current_status::from_value(json!({
                    "metadata":{"namespace":"default","name":name},
                    "spec":{"gatewayClassName":name,"sharedListenerAdmissionPending":pending,
                        "listeners":[{"name":"tcp","port":9140,"protocol":"TCP"}]}
                }))
                .unwrap();
                let conditions =
                    &mut gw.spec.current_status.as_mut().unwrap().listeners.as_mut().unwrap()[0].conditions;
                let mut programmed = conditions[0].clone();
                programmed.type_ = "Programmed".into();
                programmed.reason = "Programmed".into();
                conditions.push(programmed);
                (gw.key_name(), Arc::new(gw))
            };
            let ready = json!({"metadata":{"name":"ready"},"spec":{"controllerName":"edgion.io/gateway-controller"}});
            let late = json!({"metadata":{"name":"late"},"spec":{"controllerName":"edgion.io/gateway-controller",
                "parametersRef":{"group":"edgion.io","kind":"EdgionGatewayConfig","name":"config"}}});
            publisher.replace_gateway_classes(HashMap::from([
                ("ready".into(), Arc::new(serde_json::from_value(ready).unwrap())),
                ("late".into(), Arc::new(serde_json::from_value(late).unwrap())),
            ]));
            let routes = HashMap::from([
                tcp_owner_route("a-route", "late", &key),
                tcp_owner_route("z-route", "ready", &key),
            ]);
            for routes_first in [false, true] {
                publisher.replace_gateway_configs(HashMap::new());
                if routes_first {
                    managers.full_set(&routes);
                    handler.full_set(&HashMap::from([gateway("ready", false)]));
                    handler.partial_update(HashMap::from([gateway("late", true)]), HashMap::new(), HashSet::new());
                } else {
                    handler.full_set(&HashMap::from([gateway("ready", false), gateway("late", true)]));
                    managers.full_set(&routes);
                }
                let bound = managers.get_or_create_listener_manager(&key);
                let selected = || bound.load_route_table().match_route().unwrap().0;
                let admitted = |unit: &crate::routes::tcp::TcpRouteUnit| {
                    resolve_route_owner_scope(
                        &publisher.snapshot(),
                        &key,
                        std::slice::from_ref(&unit.accepted_attachments()[0].parent),
                        "",
                        "default",
                        "TCPRoute",
                    )
                    .is_some()
                };
                let late_route = managers.get_route("default/a-route").unwrap();
                let healthy = selected();
                assert_eq!(healthy.key_name(), "default/z-route");
                assert!(admitted(&healthy));
                assert_eq!(get_listener_gateway_info_store().get(&key).len(), 1);
                assert!(publisher
                    .snapshot()
                    .listener_index(&key)
                    .unwrap()
                    .get_gateway("default/late")
                    .is_none());

                // A policy refresh alone cannot admit a pending Gateway or authorize a stale selection.
                let config = serde_json::from_value(json!({"metadata":{"name":"config"},"spec":{}})).unwrap();
                publisher.replace_gateway_configs(HashMap::from([("config".into(), Arc::new(config))]));
                assert!(Arc::ptr_eq(&selected(), &healthy));
                assert!(!admitted(&late_route));
                handler.partial_update(
                    HashMap::new(),
                    HashMap::from([gateway("late", false)]),
                    HashSet::from(["default/ready".into()]),
                );
                assert!(Arc::ptr_eq(&selected(), &late_route));
                assert!(admitted(&late_route));
                managers.full_set(&HashMap::new());
                handler.full_set(&HashMap::new());
            }
        },
    )
    .await;
}

#[tokio::test]
async fn tcp_owner_changes_refresh_selection_on_the_same_socket() {
    use crate::plugins::publication::global_publisher;
    use crate::plugins::stream::connection_filter_bridge::resolve_route_owner_scope;
    use serde_json::json;

    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "tcp_owner_changes_refresh_selection_on_the_same_socket",
        "EDGION_TCP_OWNER_CHILD",
        "tcp",
        || async {
            let handler = GatewayHandler::new();
            let managers = get_global_tcp_route_managers();
            let key = ListenerKey::new("0.0.0.0:9140".parse().unwrap(), "TCP");
            let gateway = |name: &str, conflict: bool| {
                let mut gw: Gateway = crate::test_current_status::from_value(json!({
                    "metadata":{"namespace":"default","name":name},
                    "spec":{"gatewayClassName":"ready","listeners":[{"name":"tcp","port":9140,"protocol":"TCP"}]}
                }))
                .unwrap();
                if conflict {
                    let condition =
                        &mut gw.spec.current_status.as_mut().unwrap().listeners.as_mut().unwrap()[0].conditions[0];
                    condition.type_ = "Conflicted".into();
                    condition.reason = "ListenerConflict".into();
                }
                (gw.key_name(), Arc::new(gw))
            };
            let publisher = global_publisher();
            let ready = Arc::new(
                serde_json::from_value(json!({
                    "metadata":{"name":"ready"}, "spec":{"controllerName":"edgion.io/gateway-controller"}
                }))
                .unwrap(),
            );
            publisher.replace_gateway_classes(HashMap::from([("ready".into(), ready)]));

            for reverse in [false, true] {
                let mut gateways = [gateway("a", false), gateway("b", true)];
                let mut routes = [
                    tcp_owner_route("z-route", "a", &key),
                    tcp_owner_route("a-route", "b", &key),
                ];
                if reverse {
                    gateways.reverse();
                    routes.reverse();
                }
                handler.full_set(&HashMap::from([gateways[0].clone()]));
                managers.full_set(&HashMap::from([routes[0].clone()]));
                handler.partial_update(HashMap::from([gateways[1].clone()]), HashMap::new(), HashSet::new());
                managers.partial_update(HashMap::from([routes[1].clone()]), HashMap::new(), HashSet::new());
                let bound = managers.get_or_create_listener_manager(&key);
                let selected = || bound.load_route_table().match_route().unwrap().0;
                let z = selected();
                assert_eq!(z.key_name(), "default/z-route");
                assert_eq!(bound.load_route_table().route_count(), 2);

                // Change only the published logical owners. No route update or physical key change.
                let switch = |a, b| {
                    handler.partial_update(
                        HashMap::new(),
                        HashMap::from([gateway("a", a), gateway("b", b)]),
                        HashSet::new(),
                    )
                };
                switch(true, false);
                assert_eq!(selected().key_name(), "default/a-route");
                switch(false, true);
                assert!(Arc::ptr_eq(&selected(), &z));
                switch(true, true);
                assert!(bound.load_route_table().match_route().is_none());
                switch(false, false);
                assert_eq!(selected().key_name(), "default/a-route");

                // The same listener names and socket can acquire new allowedRoutes.
                let (name, mut limited) = gateway("b", false);
                Arc::make_mut(&mut limited).spec.listeners.as_mut().unwrap()[0].allowed_routes =
                    Some(serde_json::from_value(json!({"kinds":[{"kind":"TLSRoute"}]})).unwrap());
                handler.partial_update(HashMap::new(), HashMap::from([(name, limited)]), HashSet::new());
                assert!(Arc::ptr_eq(&selected(), &z));
                switch(false, false);
                assert_eq!(selected().key_name(), "default/a-route");

                // The first eligible owner has no policy. A healthy sibling must not take over.
                let (name, mut unavailable) = gateway("b", false);
                Arc::make_mut(&mut unavailable).spec.gateway_class_name = "missing".into();
                handler.partial_update(HashMap::new(), HashMap::from([(name, unavailable)]), HashSet::new());
                let view = publisher.snapshot();
                let scope = |unit: &crate::routes::tcp::TcpRouteUnit| {
                    resolve_route_owner_scope(
                        &view,
                        &key,
                        std::slice::from_ref(&unit.accepted_attachments()[0].parent),
                        "",
                        "default",
                        "TCPRoute",
                    )
                };
                assert!(scope(&z).is_some());
                assert_eq!(selected().key_name(), "default/a-route");
                assert!(scope(&selected()).is_none());
                managers.full_set(&HashMap::new());
                handler.full_set(&HashMap::new());
            }
        },
    )
    .await;
}

#[test]
fn gateway_scope_matches_exact_namespace_and_name() {
    let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge", "namespace": "one", "uid": "first"},
        "spec": {"gatewayClassName": "public", "listeners": []}
    }))
    .unwrap();
    assert!(gateway_in_scope(Some("one/edge"), Some("first"), "one/edge", &gateway));
    assert!(!gateway_in_scope(
        Some("one/edge"),
        Some("second"),
        "one/edge",
        &gateway
    ));
    assert!(!gateway_in_scope(Some("one/edge"), None, "two/edge", &gateway));
    assert!(!gateway_in_scope(Some("one/edge"), None, "one/edge-other", &gateway));
    assert!(gateway_in_scope(None, None, "one/edge", &gateway));
    gateway.metadata.annotations = Some(std::collections::BTreeMap::from([(
        edgion_resources::constants::annotations::edgion::DEDICATED_GATEWAY_INSTANCE.to_string(),
        "true".to_string(),
    )]));
    assert!(!gateway_in_scope(None, None, "one/edge", &gateway));
}

#[test]
fn repeated_add_replaces_gateway_used_for_rebuild() {
    let mut store = GatewayStore::new();
    let make_gateway = |hostname: &str| -> Gateway {
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": "gateway", "namespace": "apps"},
            "spec": {"gatewayClassName": "public", "listeners": [
                {"name": "web", "port": 8080, "protocol": "HTTP", "hostname": hostname}
            ]}
        }))
        .unwrap()
    };
    let old = make_gateway("old.example.com");
    let new = make_gateway("new.example.com");
    store.apply(
        &HashMap::from([(old.key_name(), Arc::new(old.clone()))]),
        &HashSet::new(),
    );
    assert_eq!(
        serde_json::to_value(store.list_gateways()).unwrap(),
        serde_json::json!([old])
    );

    store.apply(
        &HashMap::from([(new.key_name(), Arc::new(new.clone()))]),
        &HashSet::new(),
    );
    // This is the same snapshot consumed by the handler's derived rebuilds.
    assert_eq!(
        serde_json::to_value(store.list_gateways()).unwrap(),
        serde_json::json!([new])
    );
    assert_eq!(store.count(), 1);
}

#[tokio::test]
async fn backend_client_publication_full_and_partial_updates_withdraw_and_recover() {
    crate::test_subprocess::assert_in_subprocess_async("runtime::handler::tests", "backend_client_publication_full_and_partial_updates_withdraw_and_recover", "EDGION_R11_GATEWAY_HANDLER_CHILD", "publication", || async {
    let handler = GatewayHandler::new_scoped(Some("r11-handler/edge".into()));
    let key = "r11-handler/edge".to_string();
    let store = get_global_gateway_backend_tls_store();
    let owner: Gateway = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"edge","namespace":"r11-handler"},"spec":{"gatewayClassName":"public","listeners":[],
        "tls":{"backend":{"clientCertificateRef":{"name":"client"},"resolvedClientCertificate":{"metadata":{"name":"client","namespace":"r11-handler"}}}}}
    })).unwrap();
    let mut invalid = owner.clone();
    invalid
        .spec
        .tls
        .as_mut()
        .unwrap()
        .backend
        .as_mut()
        .unwrap()
        .client_certificate_ref
        .as_mut()
        .unwrap()
        .name = "retargeted".into();
    for candidate in [&owner, &invalid, &owner] {
        handler.full_set(&HashMap::from([(key.clone(), Arc::new(candidate.clone()))]));
        assert_eq!(store.get(&key).is_some(), std::ptr::eq(candidate, &owner));
    }
    handler.full_set(&HashMap::new());
    assert!(store.get(&key).is_none());
    handler.partial_update(
        HashMap::from([(key.clone(), Arc::new(owner.clone()))]),
        HashMap::new(),
        HashSet::new(),
    );
    assert!(store.get(&key).is_some());
    handler.partial_update(
        HashMap::new(),
        HashMap::from([(key.clone(), Arc::new(invalid))]),
        HashSet::new(),
    );
    assert!(store.get(&key).is_none());
    handler.partial_update(
        HashMap::new(),
        HashMap::from([(key.clone(), Arc::new(owner))]),
        HashSet::new(),
    );
    assert!(store.get(&key).is_some());
    handler.partial_update(HashMap::new(), HashMap::new(), HashSet::from([key.clone()]));
    assert!(store.get(&key).is_none());
    }).await;
}

#[tokio::test]
async fn gateway_same_key_admission_refresh_preserves_bound_route_handles() {
    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "gateway_same_key_admission_refresh_preserves_bound_route_handles",
        "EDGION_SHARED_GATEWAY_HANDLER_CHILD",
        "admission",
        || async {
            let handler = GatewayHandler::new_scoped(Some("shared-flow/edge".into()));
            let owner: Gateway = crate::test_current_status::from_value(serde_json::json!({
                "metadata":{"name":"edge","namespace":"shared-flow"},
                "spec":{"gatewayClassName":"public","listeners":[{"name":"http","port":9855,"protocol":"HTTP"}]}
            }))
            .unwrap();
            let key = owner.key_name();
            let listener_key = edgion_resources::ListenerKey::new("0.0.0.0:9855".parse().unwrap(), "HTTP");
            handler.full_set(&HashMap::from([(key.clone(), Arc::new(owner.clone()))]));
            let http = get_global_http_route_managers().get_or_create_listener_manager(&listener_key);
            let grpc = get_global_grpc_route_managers().get_or_create_listener_manager(&listener_key);
            assert!(get_listener_gateway_info_store()
                .get_index(&listener_key)
                .iter_gateways()
                .next()
                .is_some());
            let mut rejected = owner.clone();
            let condition = &mut rejected
                .spec
                .current_status
                .as_mut()
                .unwrap()
                .listeners
                .as_mut()
                .unwrap()[0]
                .conditions[0];
            condition.status = "False".into();
            condition.reason = "SharedListenerPolicyConflict".into();
            handler.partial_update(
                HashMap::new(),
                HashMap::from([(key.clone(), Arc::new(rejected.clone()))]),
                HashSet::new(),
            );
            assert!(get_listener_gateway_info_store()
                .get_index(&listener_key)
                .iter_gateways()
                .next()
                .is_none());
            assert!(Arc::ptr_eq(
                &http,
                &get_global_http_route_managers().get_or_create_listener_manager(&listener_key)
            ));
            assert!(Arc::ptr_eq(
                &grpc,
                &get_global_grpc_route_managers().get_or_create_listener_manager(&listener_key)
            ));
            assert!(http.load_route_table().hosts.is_empty());
            assert!(!grpc.load_route_table().has_routes());
            handler.full_set(&HashMap::from([(key.clone(), Arc::new(owner.clone()))]));
            assert!(get_listener_gateway_info_store()
                .get_index(&listener_key)
                .iter_gateways()
                .next()
                .is_some());
            assert!(Arc::ptr_eq(
                &http,
                &get_global_http_route_managers().get_or_create_listener_manager(&listener_key)
            ));
            assert!(Arc::ptr_eq(
                &grpc,
                &get_global_grpc_route_managers().get_or_create_listener_manager(&listener_key)
            ));
            // A rejected declaration is retained, but true removal must retire its handle.
            for partial_delete in [false, true] {
                handler.full_set(&HashMap::from([(key.clone(), Arc::new(rejected.clone()))]));
                let old_http = get_global_http_route_managers().get_or_create_listener_manager(&listener_key);
                let old_grpc = get_global_grpc_route_managers().get_or_create_listener_manager(&listener_key);
                if partial_delete {
                    handler.partial_update(HashMap::new(), HashMap::new(), HashSet::from([key.clone()]));
                } else {
                    handler.full_set(&HashMap::new());
                }
                handler.full_set(&HashMap::from([(key.clone(), Arc::new(owner.clone()))]));
                assert!(!Arc::ptr_eq(
                    &old_http,
                    &get_global_http_route_managers().get_or_create_listener_manager(&listener_key)
                ));
                assert!(!Arc::ptr_eq(
                    &old_grpc,
                    &get_global_grpc_route_managers().get_or_create_listener_manager(&listener_key)
                ));
            }
            handler.full_set(&HashMap::new());
        },
    )
    .await;
}

#[tokio::test]
async fn bound_proxy_policy_follows_full_and_partial_publications() {
    use pingora_core::protocols::l4::proxy_protocol::{ProxyProtocolAction, ProxyProtocolTrust};

    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "bound_proxy_policy_follows_full_and_partial_publications",
        "EDGION_BOUND_PROXY_HANDLER_CHILD",
        "policy",
        || async {
            let gateway: Gateway = crate::test_current_status::from_value(serde_json::json!({
                "metadata":{"name":"edge","namespace":"proxy-flow"},
                "spec":{"gatewayClassName":"public","listeners":[{"name":"tcp","port":9856,"protocol":"TCP"}]}
            }))
            .unwrap();
            let key = gateway.key_name();
            let handler = GatewayHandler::new_scoped(Some(key.clone()));
            let snapshots = |g: &Gateway| HashMap::from([(key.clone(), Arc::new(g.clone()))]);
            handler.full_set(&snapshots(&gateway));
            let prepared = handler.policy_runtime.preflight_and_freeze([&gateway]).unwrap();
            let listener = edgion_resources::ListenerKey::new("0.0.0.0:9856".parse().unwrap(), "TCP");
            let handle = prepared.get(&listener).unwrap();
            assert_eq!(handle.action(None).unwrap(), ProxyProtocolAction::Skip);

            let mut required = gateway.clone();
            required.spec.resolved_inbound_proxy_protocol = serde_json::from_value(serde_json::json!({
                "state":"ready","listenerNames":["tcp"],"policy":{"mode":"required"},"source":"inline"
            }))
            .unwrap();
            handler.partial_update(HashMap::new(), snapshots(&required), HashSet::new());
            assert_eq!(handle.action(None).unwrap(), ProxyProtocolAction::Required);
            handler.full_set(&snapshots(&gateway));
            assert_eq!(handle.action(None).unwrap(), ProxyProtocolAction::Skip);
            assert!(!handler.policy_runtime.is_fatal());
        },
    )
    .await;
}

#[tokio::test]
async fn startup_bindings_survive_rejection_but_not_replacement() {
    use crate::runtime::store::binding::ListenerBinding;
    use serde_json::json;
    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "startup_bindings_survive_rejection_but_not_replacement",
        "EDGION_BOUND_FAMILIES_CHILD",
        "admission",
        || async {
            let handler = GatewayHandler::new();
            let store = get_listener_gateway_info_store();
            let owner: Gateway = crate::test_current_status::from_value(json!({
                "metadata":{"name":"edge","namespace":"default","uid":"one","generation":2},
                "spec":{"gatewayClassName":"public","listeners":[
                    {"name":"web","port":9110,"protocol":"http"},
                    {"name":"tls","port":9111,"protocol":"TLS","tls":{"mode":"Passthrough"}},
                    {"name":"udp","port":9112,"protocol":"UDP"}
                ]}
            })).unwrap();
            let batch = |g: &Gateway| HashMap::from([(g.key_name(), Arc::new(g.clone()))]);
            let mut rejected = owner.clone();
            rejected.spec.listeners = None;
            rejected.spec.current_status = Some(serde_json::from_value(json!({
                "conditions":[{"type":"Accepted","status":"False","reason":"Invalid","message":"Invalid Gateway",
                    "observedGeneration":2,"lastTransitionTime":"2026-12-21T00:00:00Z"}]
            })).unwrap());
            let web = ListenerKey::new("0.0.0.0:9110".parse().unwrap(), "HTTP");
            let tls = ListenerKey::new("0.0.0.0:9111".parse().unwrap(), "TLS");
            let udp = ListenerKey::new("0.0.0.0:9112".parse().unwrap(), "UDP");
            let http = get_global_http_route_managers();
            let grpc = get_global_grpc_route_managers();
            let stream = get_global_tls_route_managers();
            let datagram = get_global_udp_route_managers();
            let route: edgion_resources::UDPRoute = crate::test_current_status::from_value(json!({
                "metadata":{"name":"echo","namespace":"default"},
                "spec":{"resolvedStatusController":"edgion.io/gateway-controller",
                    "parentRefs":[{"name":"edge","sectionName":"udp","port":9112}],
                    "resolvedListenerAttachments":[{"gatewayNamespace":"default","gatewayName":"edge","listenerName":"udp","listenerKey":udp}],
                    "resolvedListeners":[udp], "rules":[{"backendRefs":[{"name":"echo","port":80}]}]}
            })).unwrap();
            // A stale earlier key for the right socket but the wrong section
            // must not mask the valid attachment during either rebuild.
            let mut stale = route.clone();
            stale.metadata.name = Some("a-stale".into());
            stale.spec.resolved_listener_attachments.as_mut().unwrap()[0].listener_name = "other".into();
            let routes = HashMap::from([(route.key_name(),Arc::new(route)),(stale.key_name(),Arc::new(stale))]);
            for route_first in [false,true] {
                store.rebuild(&[]);
                handler.full_set(&batch(&owner));
                assert!(store.http_route_manager_keys().1.contains(&web));
                let bindings = owner.spec.listeners.iter().flatten().map(|l| {
                    let addr = ([0,0,0,0],l.port as u16).into();
                    (ListenerKey::new(addr,&l.protocol), ListenerBinding::new(addr,&owner,l).unwrap())
                }).collect();
                {
                    let _guard = get_global_tcp_route_managers().lock_rebuild();
                    store.snapshot().register(bindings).unwrap();
                }
                let h = http.get_or_create_listener_manager(&web);
                let g = grpc.get_or_create_listener_manager(&web);
                let t = stream.get_or_create_listener_manager(&tls);
                let u = datagram.get_or_create_listener_manager(&udp);
                let mut changed_h2 = owner.clone();
                changed_h2.metadata.annotations = Some([(
                    edgion_resources::constants::annotations::edgion::ENABLE_HTTP2.into(),
                    "false".into()
                )].into());
                handler.partial_update(HashMap::new(),batch(&changed_h2),HashSet::new());
                assert_eq!(store.stats().binding_count, 3);
                assert!(Arc::ptr_eq(&h,&http.get_or_create_listener_manager(&web)));
                assert!(Arc::ptr_eq(&g,&grpc.get_or_create_listener_manager(&web)));
                if route_first {
                    datagram.full_set(&routes);
                    assert_eq!(u.load_route_table().match_route().unwrap().key_name(),"default/echo");
                }
                handler.partial_update(HashMap::new(),batch(&rejected),HashSet::new());
                handler.full_set(&batch(&rejected));
                http.full_set(&HashMap::new());
                grpc.full_set(&HashMap::new());
                stream.full_set(&HashMap::new());
                datagram.full_set(&HashMap::new());
                assert_eq!(store.stats().binding_count, 3);
                assert_eq!(store.stats().listener_count, 0);
                if route_first {
                    datagram.partial_update(routes.clone(),HashMap::new(),HashSet::new());
                }
                assert!(u.load_route_table().match_route().is_none());
                handler.full_set(&batch(&owner));
                if !route_first { datagram.full_set(&routes); }
                assert_eq!(u.load_route_table().match_route().unwrap().key_name(),"default/echo");
                assert!(Arc::ptr_eq(&h,&http.get_or_create_listener_manager(&web)));
                assert!(Arc::ptr_eq(&g,&grpc.get_or_create_listener_manager(&web)));
                assert!(Arc::ptr_eq(&t,&stream.get_or_create_listener_manager(&tls)));
                // An explicit wildcard can alias the inherited logical key.
                // A second otherwise valid owner must not use this service.
                let mut other = owner.clone();
                other.metadata.name = Some("alias".into());
                other.metadata.uid = Some("alias-id".into());
                other.spec.listeners.as_mut().unwrap().retain(|l| l.name == "udp");
                other.metadata.annotations = Some([(
                    edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP.to_string(),
                    "0.0.0.0".to_string()
                )].into());
                handler.partial_update(batch(&other),HashMap::new(),HashSet::new());
                assert!(u.load_route_table().match_route().is_none());
                handler.full_set(&batch(&owner));
                assert_eq!(u.load_route_table().match_route().unwrap().key_name(),"default/echo");
                if route_first {
                    let mut redirect = owner.clone();
                    redirect.metadata.annotations = Some([(
                        edgion_resources::constants::annotations::edgion::HTTP_TO_HTTPS_REDIRECT.into(),
                        "true".into()
                    )].into());
                    handler.full_set(&batch(&redirect));
                    assert_eq!(store.stats().binding_count, 2);
                    assert!(!Arc::ptr_eq(&h,&http.get_or_create_listener_manager(&web)));
                    assert!(!Arc::ptr_eq(&g,&grpc.get_or_create_listener_manager(&web)));
                }
                let mut replacement = owner.clone();
                replacement.metadata.uid = Some("two".into());
                handler.full_set(&batch(&replacement));
                assert_eq!(store.stats().binding_count, 0);
                assert!(!Arc::ptr_eq(&h,&http.get_or_create_listener_manager(&web)));
                assert!(!Arc::ptr_eq(&g,&grpc.get_or_create_listener_manager(&web)));
                assert!(!Arc::ptr_eq(&t,&stream.get_or_create_listener_manager(&tls)));
                assert!(!Arc::ptr_eq(&u,&datagram.get_or_create_listener_manager(&udp)));
                assert!(u.load_route_table().match_route().is_none());
                datagram.full_set(&HashMap::new());
                handler.full_set(&HashMap::new());
            }
        }
    ).await;
}

#[tokio::test]
async fn udp_membership_change_does_not_rebuild_other_families() {
    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "udp_membership_change_does_not_rebuild_other_families",
        "EDGION_SCOPED_FAMILY_CHILD",
        "admission",
        || async {
            let handler = GatewayHandler::new();
            let batch = |protocol: &str, port: i32| {
                let gateway: Gateway = crate::test_current_status::from_value(serde_json::json!({
                    "metadata":{"name":protocol.to_ascii_lowercase(),"namespace":"default"},
                    "spec":{"gatewayClassName":"public","listeners":[{"name":"main","port":port,"protocol":protocol}]}
                }))
                .unwrap();
                HashMap::from([(gateway.key_name(), Arc::new(gateway))])
            };
            handler.full_set(&batch("HTTP", 9121));
            let key = ListenerKey::new("0.0.0.0:9121".parse().unwrap(), "HTTP");
            let http = get_global_http_route_managers().get_or_create_listener_manager(&key);
            let grpc = get_global_grpc_route_managers().get_or_create_listener_manager(&key);
            let old_http = http.load_route_table();
            let old_grpc = grpc.load_route_table();
            handler.partial_update(batch("UDP", 9122), HashMap::new(), HashSet::new());
            assert_eq!(get_global_http_route_managers().stats().listener_count, 1);
            assert_eq!(get_global_grpc_route_managers().stats().listener_count, 1);
            assert_eq!(get_global_tcp_route_managers().stats().listener_count, 0);
            assert_eq!(get_global_tls_route_managers().stats().listener_count, 0);
            assert_eq!(get_global_udp_route_managers().stats().listener_count, 1);
            let mut update = batch("HTTP", 9121);
            let gateway = Arc::make_mut(update.values_mut().next().unwrap());
            gateway.metadata.annotations = Some(
                [(
                    edgion_resources::constants::annotations::edgion::REQUIRE_SNI_HOST_MATCH.to_string(),
                    "true".to_string(),
                )]
                .into(),
            );
            handler.partial_update(HashMap::new(), update, HashSet::new());
            let view = crate::plugins::publication::global_publisher().snapshot();
            assert_eq!(
                view.listener_index(&key)
                    .unwrap()
                    .get("default/http", "main")
                    .unwrap()
                    .info
                    .require_sni_host_match,
                Some(true)
            );
            assert!(Arc::ptr_eq(&old_http, &http.load_route_table()));
            assert!(Arc::ptr_eq(&old_grpc, &grpc.load_route_table()));
        },
    )
    .await;
}

#[tokio::test]
async fn bind_alias_withholds_routes_without_retiring_continuous_web_and_tls_managers() {
    use crate::plugins::publication::{global_publisher, ConnectionView};
    use crate::plugins::stream::StreamPluginConnectionFilter;
    use crate::runtime::store::binding::ListenerBinding;
    use edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP;
    use serde_json::json;

    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "bind_alias_withholds_routes_without_retiring_continuous_web_and_tls_managers",
        "EDGION_BIND_ALIAS_CHILD",
        "admission",
        || async {
            let handler = GatewayHandler::new();
            let store = get_listener_gateway_info_store();
            let gateway = |name: &str, explicit: bool| {
                let host = format!("{name}.test");
                let mut g: Gateway = crate::test_current_status::from_value(json!({
                    "metadata":{"name":name,"namespace":"default","uid":name},
                    "spec":{"gatewayClassName":"public","listeners":[
                        {"name":"http","port":9114,"protocol":"HTTP","hostname":host},
                        {"name":"https","port":9115,"protocol":"HTTPS","hostname":host},
                        {"name":"tls","port":9116,"protocol":"TLS","hostname":host,"tls":{"mode":"Passthrough"}}
                    ]}
                }))
                .unwrap();
                if explicit {
                    g.metadata.annotations = Some([(LOCAL_BIND_IP.into(), "0.0.0.0".into())].into());
                }
                Arc::new(g)
            };
            let http = get_global_http_route_managers();
            let grpc = get_global_grpc_route_managers();
            let tls = get_global_tls_route_managers();
            for partial in [false, true] {
                for explicit in [false, true] {
                    let a = gateway("a", explicit);
                    let b = gateway("b", !explicit);
                    let original = HashMap::from([(a.key_name(), a.clone())]);
                    let alias = HashMap::from([(b.key_name(), b.clone())]);
                    // Each case simulates a fresh process with its own startup address.
                    store.rebuild(&[]);
                    handler.full_set(&original);
                    let bindings: HashMap<_, _> = a
                        .spec
                        .listeners
                        .iter()
                        .flatten()
                        .map(|listener| {
                            let addr = ([0, 0, 0, 0], listener.port as u16).into();
                            (
                                ListenerKey::new(addr, &listener.protocol),
                                ListenerBinding::new(addr, &a, listener).unwrap(),
                            )
                        })
                        .collect();
                    let web: Vec<_> = bindings
                        .keys()
                        .filter(|key| key.protocol() != "TLS")
                        .map(|key| {
                            (
                                key.clone(),
                                http.get_or_create_listener_manager(key),
                                grpc.get_or_create_listener_manager(key),
                            )
                        })
                        .collect();
                    let stream = ListenerKey::new("0.0.0.0:9116".parse().unwrap(), "TLS");
                    let t = tls.get_or_create_listener_manager(&stream);
                    {
                        let _guard = get_global_tcp_route_managers().lock_rebuild();
                        store.snapshot().register(bindings).unwrap();
                    }
                    let check = |withheld| {
                        let snapshot = store.snapshot();
                        let publication = crate::plugins::publication::global_publisher().snapshot();
                        assert_eq!(snapshot.bound_keys().count(), 3);
                        for key in snapshot.bound_keys() {
                            // Recovery may publish cached Routes before the alias deletion.
                            let owners = publication.listener_index(key).unwrap();
                            assert!(owners.get_gateway("default/a").is_some());
                            assert!(owners.get_gateway("default/b").is_none());
                            assert!(matches!(publication.connection(key), ConnectionView::Empty));
                            assert_eq!(snapshot.withheld(key), withheld);
                            if withheld {
                                assert!(snapshot.index(key).is_none());
                            } else {
                                let index = snapshot.index(key).unwrap();
                                assert!(index.get_gateway("default/a").is_some());
                                assert!(index.get_gateway("default/b").is_none());
                            }
                        }
                        for (key, h, g) in &web {
                            assert!(Arc::ptr_eq(h, &http.get_or_create_listener_manager(key)));
                            assert!(Arc::ptr_eq(g, &grpc.get_or_create_listener_manager(key)));
                        }
                        assert!(Arc::ptr_eq(&t, &tls.get_or_create_listener_manager(&stream)));
                    };
                    check(false);
                    // An unrelated pending peer cannot displace the sole owner,
                    // whether it appears before or after projection withdrawal.
                    let mut pending = gateway("pending", explicit);
                    Arc::make_mut(&mut pending).spec.shared_listener_admission_pending = true;
                    Arc::make_mut(&mut pending).spec.gateway_class_name = "missing-target".into();
                    let pending_batch = HashMap::from([(pending.key_name(), pending.clone())]);
                    let mut rejected = (*a).clone();
                    rejected.spec.listeners = None;
                    rejected.spec.current_status = Some(serde_json::from_value(json!({
                        "conditions":[{"type":"Accepted","status":"False","reason":"Invalid","message":"Invalid Gateway",
                            "lastTransitionTime":"2026-12-21T00:00:00Z"}]
                    })).unwrap());
                    let mut paused = HashMap::from([(a.key_name(), Arc::new(rejected))]);
                    if partial {
                        handler.partial_update(pending_batch.clone(), HashMap::new(), HashSet::new());
                        check(false);
                    } else {
                        handler.full_set(&paused);
                        assert_eq!(store.stats().binding_count, 3);
                    }
                    paused.extend(pending_batch);
                    handler.full_set(&paused);
                    handler.full_set(&paused);
                    assert_eq!(store.stats().binding_count, 3);
                    assert_eq!(store.stats().listener_count, 0);
                    handler.partial_update(HashMap::new(), original.clone(), HashSet::new());
                    check(false);
                    handler.partial_update(HashMap::new(), HashMap::new(), HashSet::from([pending.key_name()]));
                    check(false);
                    if partial {
                        handler.partial_update(alias.clone(), HashMap::new(), HashSet::new());
                        check(true);
                        handler.partial_update(HashMap::new(), HashMap::new(), HashSet::from([b.key_name()]));
                    } else {
                        let mut mixed = original.clone();
                        mixed.extend(alias.clone());
                        handler.full_set(&mixed);
                        check(true);
                        handler.full_set(&original);
                    }
                    check(false);
                    // Removing A during a second conflict must not transfer its socket to B.
                    handler.partial_update(alias.clone(), HashMap::new(), HashSet::new());
                    check(true);
                    if partial {
                        handler.partial_update(HashMap::new(), HashMap::new(), HashSet::from([a.key_name()]));
                    } else {
                        handler.full_set(&alias);
                    }
                    for replay in 0..3 {
                        match replay {
                            1 => handler.partial_update(HashMap::new(), alias.clone(), HashSet::new()),
                            2 => handler.full_set(&alias),
                            _ => {}
                        }
                        let snapshot = store.snapshot();
                        assert_eq!(snapshot.bound_keys().count(), 0);
                        let publication = global_publisher().snapshot();
                        for key in web.iter().map(|(key, _, _)| key).chain([&stream]) {
                            let entry = snapshot
                                .index(key)
                                .unwrap()
                                .get_gateway("default/b")
                                .unwrap()
                                .iter()
                                .next()
                                .unwrap();
                            assert!(publication.listener_index(key).is_none(), "{key} must reject the alias");
                            assert!(matches!(publication.connection(key), ConnectionView::Unavailable));
                            let filter = StreamPluginConnectionFilter::new(key.clone(), entry.port as u16);
                            assert!(filter.accept(None, 1).await.is_none());
                        }
                        for (key, h, g) in &web {
                            assert!(!Arc::ptr_eq(h, &http.get_or_create_listener_manager(key)));
                            assert!(!Arc::ptr_eq(g, &grpc.get_or_create_listener_manager(key)));
                        }
                        assert!(!Arc::ptr_eq(&t, &tls.get_or_create_listener_manager(&stream)));
                    }
                    handler.full_set(&HashMap::new());
                }
            }
        },
    )
    .await;
}

#[tokio::test]
async fn shared_web_owners_survive_pending_admission_but_new_claimants_cannot_bridge_removal() {
    use crate::runtime::store::binding::ListenerBinding;
    use serde_json::json;
    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::handler::tests",
        "shared_web_owners_survive_pending_admission_but_new_claimants_cannot_bridge_removal",
        "EDGION_SHARED_PENDING_CHILD",
        "admission",
        || async {
            let handler = GatewayHandler::new();
            let store = get_listener_gateway_info_store();
            let key = ListenerKey::new("0.0.0.0:9113".parse().unwrap(), "HTTP");
            let gateway = |name: &str, pending: bool| {
                let mut g: Gateway = crate::test_current_status::from_value(json!({
                    "metadata":{"name":name,"namespace":"default","uid":name},
                    "spec":{"gatewayClassName":"public","listeners":[
                        {"name":"web","port":9113,"protocol":"HTTP","hostname":format!("{name}.test")}
                    ]}
                }))
                .unwrap();
                g.spec.shared_listener_admission_pending = pending;
                Arc::new(g)
            };
            let batch = |owners: &[Arc<Gateway>]| {
                owners
                    .iter()
                    .map(|g| (g.key_name(), g.clone()))
                    .collect::<HashMap<_, _>>()
            };
            let a = gateway("a", false);
            let b = gateway("b", false);
            let healthy = batch(&[a.clone(), b.clone()]);
            let pending = batch(&[gateway("a", true), gateway("b", true)]);
            let http = get_global_http_route_managers();
            let grpc = get_global_grpc_route_managers();
            for survivor in [&a, &b] {
                store.rebuild(&[]);
                handler.full_set(&healthy);
                let binding =
                    ListenerBinding::new(([0, 0, 0, 0], 9113).into(), &a, &a.spec.listeners.as_ref().unwrap()[0])
                        .unwrap();
                {
                    let _guard = get_global_tcp_route_managers().lock_rebuild();
                    store
                        .snapshot()
                        .register(HashMap::from([(key.clone(), binding)]))
                        .unwrap();
                }
                let h = http.get_or_create_listener_manager(&key);
                let g = grpc.get_or_create_listener_manager(&key);
                handler.full_set(&healthy);
                handler.full_set(&pending);
                handler.full_set(&pending);
                assert!(store.get(&key).is_empty());
                let remaining = HashMap::from([(survivor.key_name(), pending[&survivor.key_name()].clone())]);
                handler.full_set(&remaining);
                handler.full_set(&batch(std::slice::from_ref(survivor)));
                assert_eq!(store.get(&key).len(), 1);
                assert!(Arc::ptr_eq(&h, &http.get_or_create_listener_manager(&key)));
                assert!(Arc::ptr_eq(&g, &grpc.get_or_create_listener_manager(&key)));

                if survivor.key_name() == a.key_name() {
                    handler.partial_update(batch(&[gateway("new", true)]), HashMap::new(), HashSet::new());
                    handler.full_set(&batch(&[gateway("new", false)]));
                } else {
                    // The continuing owner is pending. Its application proxy
                    // cannot serve a new redirect-only declaration.
                    let mut redirect = gateway("new", false);
                    Arc::make_mut(&mut redirect).metadata.annotations = Some(
                        [(
                            edgion_resources::constants::annotations::edgion::HTTP_TO_HTTPS_REDIRECT.into(),
                            "true".into(),
                        )]
                        .into(),
                    );
                    handler.full_set(&batch(&[gateway("b", true), redirect]));
                }
                assert_eq!(store.stats().binding_count, 0);
                assert!(!Arc::ptr_eq(&h, &http.get_or_create_listener_manager(&key)));
                handler.full_set(&HashMap::new());
            }
        },
    )
    .await;
}
