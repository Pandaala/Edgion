use super::*;
use crate::routes::l4_rebuild::{rebuild_affected_l4_listener_managers, rebuild_all_l4_listener_managers};
use edgion_resources::resources::common::ParentReference;
use edgion_resources::resources::tcp_route::TCPRouteSpec;
use edgion_resources::Gateway;

fn make_listener_key(port: u16, protocol: &str) -> ListenerKey {
    let addr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port);
    ListenerKey::new(addr, protocol)
}

fn create_test_tcp_route(namespace: &str, name: &str, listener_key: ListenerKey) -> TCPRoute {
    crate::test_current_status::processed(TCPRoute {
        metadata: kube::api::ObjectMeta {
            namespace: Some(namespace.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        spec: TCPRouteSpec {
            current_status: None,
            resolved_status_controller: Some("edgion.io/gateway-controller".into()),
            parent_refs: Some(vec![ParentReference {
                group: Some("gateway.networking.k8s.io".to_string()),
                kind: Some("Gateway".to_string()),
                namespace: Some(namespace.to_string()),
                name: "test-gateway".to_string(),
                section_name: Some("tcp".to_string()),
                port: None,
            }]),
            rules: Some(vec![]),
            resolved_listeners: Some(vec![listener_key.clone()]),
            resolved_listener_attachments: Some(vec![
                crate::test_current_status::listener_grant(namespace, "test-gateway", "tcp", listener_key).attachment,
            ]),
        },
        status: None,
    })
}

fn test_unit(namespace: &str, name: &str, listener_key: ListenerKey) -> Arc<TcpRouteUnit> {
    Arc::new(TcpRouteUnit::from_route(Arc::new(create_test_tcp_route(namespace, name, listener_key))).unwrap())
}

/// Drive the shared helper directly with a synthetic `active` PGIS snapshot
/// so tests do not race against the global `ListenerGatewayInfoStore`.
fn drive_rebuild_all(managers: &GlobalTcpRouteManagers, active: Vec<ListenerKey>) {
    rebuild_all_l4_listener_managers(
        "global_tcp_route_managers",
        &managers.by_listener,
        &managers.route_cache,
        active,
        |u| resolved_listeners_for_route(u.route()).to_vec(),
        |k| managers.get_or_create_listener_manager(k),
        |m, units| m.rebuild(units),
    );
}

fn drive_rebuild_affected(
    managers: &GlobalTcpRouteManagers,
    affected: &HashSet<ListenerKey>,
    active: Vec<ListenerKey>,
) {
    rebuild_affected_l4_listener_managers(
        "global_tcp_route_managers",
        &managers.by_listener,
        &managers.route_cache,
        affected,
        active,
        |u| resolved_listeners_for_route(u.route()).to_vec(),
        |k| managers.get_or_create_listener_manager(k),
        |m, units| m.rebuild(units),
    );
}

/// Invariant: `rebuild_all` must clear the route table of an active listener
/// that previously had routes but now has none. Without the clear-pass, the
/// listener's `ArcSwap<TcpRouteTable>` retains the previous snapshot and the
/// data plane keeps forwarding to deleted backends.
#[test]
fn test_rebuild_all_clears_active_listener_with_no_routes() {
    let managers = GlobalTcpRouteManagers::new();
    let listener_a = make_listener_key(9000, "TCP");
    let listener_b = make_listener_key(9001, "TCP");

    // Seed B's manager with a prior route to mimic state from an earlier
    // rebuild_all (the by_listener entry pre-exists).
    let mgr_b = managers.get_or_create_listener_manager(&listener_b);
    let mut prior: HashMap<String, Arc<TcpRouteUnit>> = HashMap::new();
    prior.insert(
        "default/prior".to_string(),
        test_unit("default", "prior", listener_b.clone()),
    );
    mgr_b.rebuild(&prior);
    assert_eq!(mgr_b.load_route_table().route_count(), 1, "precondition: B has 1 route");

    // Current route_cache only references listener A.
    managers.insert_route(test_unit("default", "route-a", listener_a.clone()));

    // Both A and B are still active in PGIS.
    drive_rebuild_all(&managers, vec![listener_a.clone(), listener_b.clone()]);

    // B's snapshot must be cleared, not stale.
    assert_eq!(
        mgr_b.load_route_table().route_count(),
        0,
        "active-but-no-routes listener should be cleared"
    );
    // A should hold its current route.
    let mgr_a = managers
        .by_listener
        .get(&listener_a)
        .map(|e| e.value().clone())
        .unwrap();
    assert_eq!(mgr_a.load_route_table().route_count(), 1, "A retains its route");
    // Neither is removed from by_listener (both still active).
    assert!(managers.by_listener.contains_key(&listener_a));
    assert!(managers.by_listener.contains_key(&listener_b));
}

/// `rebuild_all` drops `by_listener` entries that have no routes AND are
/// no longer active in PGIS.
#[test]
fn test_rebuild_all_removes_stale_inactive_listener() {
    let managers = GlobalTcpRouteManagers::new();
    let stale = make_listener_key(9100, "TCP");

    // Retain the same manager Arc a live proxy would hold and seed a real route.
    let retained = managers.get_or_create_listener_manager(&stale);
    let mut prior = HashMap::new();
    prior.insert(
        "default/prior".to_string(),
        test_unit("default", "prior", stale.clone()),
    );
    retained.rebuild(&prior);
    assert_eq!(retained.load_route_table().route_count(), 1);
    assert!(managers.by_listener.contains_key(&stale));

    // No routes, no active listeners.
    drive_rebuild_all(&managers, vec![]);

    assert!(
        !managers.by_listener.contains_key(&stale),
        "by_listener entry with no routes and not in PGIS should be removed"
    );
    assert_eq!(
        retained.load_route_table().route_count(),
        0,
        "a retained handle must be cleared when its registry entry is removed"
    );
    let recreated = managers.get_or_create_listener_manager(&stale);
    assert!(!Arc::ptr_eq(&retained, &recreated));
}

/// `rebuild_affected` rebuilds only the listeners passed in `affected`,
/// and on an affected listener that has no routes, clears its snapshot.
#[test]
fn test_rebuild_affected_clears_listener_with_empty_bucket() {
    let managers = GlobalTcpRouteManagers::new();
    let listener = make_listener_key(9200, "TCP");

    // Pre-seed the listener with a route so the route_table is non-empty.
    let mgr = managers.get_or_create_listener_manager(&listener);
    let mut prior: HashMap<String, Arc<TcpRouteUnit>> = HashMap::new();
    prior.insert(
        "default/prior".to_string(),
        test_unit("default", "prior", listener.clone()),
    );
    mgr.rebuild(&prior);
    assert_eq!(mgr.load_route_table().route_count(), 1);

    // route_cache is empty (all routes for this listener were removed); the
    // listener is still active in PGIS and is in `affected`.
    let mut affected: HashSet<ListenerKey> = HashSet::new();
    affected.insert(listener.clone());
    drive_rebuild_affected(&managers, &affected, vec![listener.clone()]);

    assert_eq!(
        mgr.load_route_table().route_count(),
        0,
        "affected listener with no routes should be cleared"
    );
    assert!(
        managers.by_listener.contains_key(&listener),
        "active listener stays in by_listener even when cleared"
    );
}

/// `rebuild_affected` orphan-sweep removes by_listener entries that are
/// not referenced by any current route and no longer active in PGIS.
#[test]
fn test_rebuild_affected_orphan_sweep() {
    let managers = GlobalTcpRouteManagers::new();
    let affected_key = make_listener_key(9300, "TCP");
    let orphan_key = make_listener_key(9301, "TCP");

    // Retain and seed the orphan manager as a live proxy could have done
    // before its listener disappeared from PGIS.
    let retained_orphan = managers.get_or_create_listener_manager(&orphan_key);
    let mut prior = HashMap::new();
    prior.insert(
        "default/orphan-prior".to_string(),
        test_unit("default", "orphan-prior", orphan_key.clone()),
    );
    retained_orphan.rebuild(&prior);
    assert_eq!(retained_orphan.load_route_table().route_count(), 1);
    // And the affected listener which currently has a route.
    managers.insert_route(test_unit("default", "route-x", affected_key.clone()));

    let mut affected: HashSet<ListenerKey> = HashSet::new();
    affected.insert(affected_key.clone());
    drive_rebuild_affected(&managers, &affected, vec![affected_key.clone()]);

    assert!(
        !managers.by_listener.contains_key(&orphan_key),
        "orphan by_listener entry should be swept"
    );
    assert_eq!(
        retained_orphan.load_route_table().route_count(),
        0,
        "the orphan sweep must clear a retained manager handle"
    );
    let recreated = managers.get_or_create_listener_manager(&orphan_key);
    assert!(!Arc::ptr_eq(&retained_orphan, &recreated));
    assert!(managers.by_listener.contains_key(&affected_key));
}

/// Invariant: a listener-table rebuild must Arc-CLONE the cached unit, never
/// rebuild it. If the served unit is the same `Arc` as the cached one, its
/// `backend_finder` (and WRR cursor) is preserved across rebuilds, so an
/// unrelated route/listener change does not reset a route's load-balancing
/// distribution. A reintroduction of "build the unit inside `from_units`"
/// would make `ptr_eq` fail here.
#[test]
fn test_unit_arc_reused_across_table_rebuild() {
    let _listener = crate::test_current_status::tcp_listener(9700, &[("default", "test-gateway", "tcp")]);
    let managers = GlobalTcpRouteManagers::new();
    let key = make_listener_key(9700, "TCP");
    managers.insert_route(test_unit("default", "route1", key.clone()));
    let cached = managers.get_route("default/route1").unwrap();

    // Gateway-driven rebuild of the listener's table.
    drive_rebuild_all(&managers, vec![key.clone()]);
    let served = managers
        .by_listener
        .get(&key)
        .unwrap()
        .load_route_table()
        .match_route()
        .unwrap()
        .0;
    assert!(
        Arc::ptr_eq(&cached, &served),
        "table must serve the cached unit Arc, not a freshly-built one"
    );

    // A second rebuild must still serve the very same Arc.
    drive_rebuild_all(&managers, vec![key.clone()]);
    let served2 = managers
        .by_listener
        .get(&key)
        .unwrap()
        .load_route_table()
        .match_route()
        .unwrap()
        .0;
    assert!(
        Arc::ptr_eq(&cached, &served2),
        "unit Arc must survive repeated rebuilds"
    );
}

#[test]
fn bound_tcp_manager_survives_protocol_conflict_without_routes() {
    use crate::runtime::store::listener_gateway_info::TestListenerIndexGuard;
    use crate::runtime::store::ListenerGatewayInfoStore;
    use edgion_resources::Gateway;
    use serde_json::json;

    let gateway: Gateway = crate::test_current_status::from_value(json!({
        "metadata": {"namespace":"default", "name":"test-gateway"},
        "spec": {"gatewayClassName":"shared", "listeners":[{"name":"tcp","port":8443,"protocol":"TCP"}]}
    }))
    .unwrap();
    let mut conflict = gateway.clone();
    conflict.spec.listeners.as_mut().unwrap().push(
        serde_json::from_value(json!({
            "name":"web","port":8443,"protocol":"HTTP","hostname":"web.example.com"
        }))
        .unwrap(),
    );
    conflict.spec.current_status = Some(
        serde_json::from_value(json!({
            "listeners": (["tcp","web"].map(|name| json!({
                "name":name, "supportedKinds":[], "attachedRoutes":0,
                "conditions":[{"type":"Conflicted","status":"True","reason":"ProtocolConflict",
                    "message":"Incompatible protocols","lastTransitionTime":"2026-12-19T00:00:00Z"}]
            })))
        }))
        .unwrap(),
    );
    let key = make_listener_key(8443, "TCP");
    let affected = HashSet::from([key.clone()]);
    for delete_last in [false, true] {
        let store = ListenerGatewayInfoStore::new();
        let managers = GlobalTcpRouteManagers::new();
        let active = || {
            store
                .snapshot()
                .stream_route_manager_keys("TCP", |k| managers.by_listener.contains_key(k))
        };
        let mut current = None;
        let mut publish = |gw: &Gateway| {
            let changes = store.rebuild_with_isolation(std::slice::from_ref(gw), HashSet::new());
            // A thread-local override also shadows reads from this local store.
            drop(current.take());
            current = Some(TestListenerIndexGuard::install(key.clone(), store.get_index(&key)));
            changes
        };
        publish(&conflict);
        drive_rebuild_all(&managers, active());
        assert!(
            !managers.by_listener.contains_key(&key),
            "no new manager for a skipped service"
        );

        publish(&gateway);
        drive_rebuild_all(&managers, active());
        let bound = managers.get_or_create_listener_manager(&key);
        if delete_last {
            managers.insert_route(test_unit("default", "old", key.clone()));
            drive_rebuild_affected(&managers, &affected, active());
            assert!(bound.load_route_table().match_route().is_some());
        }
        let changes = publish(&conflict);
        assert!(changes.tcp);
        assert!(store
            .snapshot()
            .stream_route_manager_keys("TCP", |_| true)
            .contains(&key));
        assert!(store.get(&key).is_empty(), "retention must not authorize forwarding");
        drive_rebuild_all(&managers, active());
        if delete_last {
            managers.remove_route("default/old");
            drive_rebuild_affected(&managers, &affected, active());
        }
        assert!(bound.load_route_table().match_route().is_none());
        publish(&gateway);
        drive_rebuild_all(&managers, active());
        assert!(Arc::ptr_eq(&bound, &managers.get_or_create_listener_manager(&key)));
        let new_route = test_unit("default", "new", key.clone());
        managers.insert_route(new_route.clone());
        drive_rebuild_affected(&managers, &affected, active());
        assert!(Arc::ptr_eq(
            &new_route,
            &bound.load_route_table().match_route().unwrap().0
        ));
        assert!(store.get_index(&key).get("default/test-gateway", "tcp").is_some());

        publish(&conflict);
        managers.remove_route("default/new");
        let changes = store.rebuild_with_isolation(&[], HashSet::new());
        assert!(changes.tcp);
        assert!(store.snapshot().stream_route_manager_keys("TCP", |_| true).is_empty());
        drive_rebuild_all(&managers, active());
        assert!(!managers.by_listener.contains_key(&key));
        assert!(bound.load_route_table().match_route().is_none());
    }
}

fn tcp_gateway(name: &str) -> Gateway {
    crate::test_current_status::from_value(serde_json::json!({
        "metadata":{"namespace":"default","name":name},
        "spec":{"gatewayClassName":"shared","listeners":[{"name":"tcp","port":9141,"protocol":"TCP"}]}
    }))
    .unwrap()
}

fn rejected_projection(gateway: &Gateway) -> Gateway {
    let mut rejected = gateway.clone();
    rejected.spec.listeners = None;
    rejected.spec.current_status = Some(
        serde_json::from_value(serde_json::json!({
            "conditions":[{"type":"Accepted","status":"False","reason":"Invalid","message":"Invalid Gateway",
                "lastTransitionTime":"2026-12-21T00:00:00Z"}]
        }))
        .unwrap(),
    );
    rejected
}

fn gateway_batch(gateways: &[&Gateway]) -> HashMap<String, Arc<Gateway>> {
    use edgion_resources::ResourceMeta;
    gateways.iter().map(|&g| (g.key_name(), Arc::new(g.clone()))).collect()
}

impl GlobalTcpRouteManagers {
    pub(crate) fn register_listener(
        &self,
        key: &ListenerKey,
        addr: std::net::SocketAddr,
        gateway: &Gateway,
        selected: &Arc<crate::runtime::store::listener_gateway_info::ListenerGatewayInfoSnapshot>,
    ) -> anyhow::Result<Arc<TcpPortRouteManager>> {
        let _guard = self.lock_rebuild();
        let listener = &gateway.spec.listeners.as_ref().unwrap()[0];
        let binding = crate::runtime::store::binding::ListenerBinding::new(addr, gateway, listener)?;
        selected.register(HashMap::from([(key.clone(), binding)]))?;
        Ok(self.get_or_create_listener_manager_locked(key))
    }
}

fn register(key: &ListenerKey, gateway: &Gateway) -> Arc<TcpPortRouteManager> {
    get_global_tcp_route_managers()
        .register_listener(
            key,
            ([0, 0, 0, 0], 9141).into(),
            gateway,
            &get_listener_gateway_info_store().snapshot(),
        )
        .unwrap()
}

#[tokio::test]
async fn bound_tcp_manager_survives_unprogrammed_and_pending_declarations() {
    use edgion_common::conf_sync::traits::ConfHandler;
    use serde_json::json;

    crate::test_subprocess::assert_in_subprocess_async(
        "routes::tcp::routes_mgr::tests",
        "bound_tcp_manager_survives_unprogrammed_and_pending_declarations",
        "EDGION_TCP_UNPROGRAMMED_CHILD",
        "tcp",
        || async {
            let handler = crate::runtime::create_gateway_handler();
            let managers = get_global_tcp_route_managers();
            let key = make_listener_key(9141, "TCP");
            let gateway = tcp_gateway("test-gateway");
            let mut unprogrammed = gateway.clone();
            unprogrammed.spec.listeners.as_mut().unwrap()[0].allowed_routes =
                Some(serde_json::from_value(json!({"kinds":[{"kind":"TLSRoute"}]})).unwrap());
            let conditions = &mut unprogrammed
                .spec
                .current_status
                .as_mut()
                .unwrap()
                .listeners
                .as_mut()
                .unwrap()[0]
                .conditions;
            for (kind, reason) in [
                ("Programmed", "Invalid"),
                ("Conflicted", "NoConflicts"),
                ("ResolvedRefs", "InvalidRouteKinds"),
            ] {
                let mut condition = conditions[0].clone();
                condition.type_ = kind.into();
                condition.status = "False".into();
                condition.reason = reason.into();
                conditions.push(condition);
            }
            let mut pending = gateway.clone();
            pending.spec.shared_listener_admission_pending = true;
            let rejected = rejected_projection(&gateway);
            let snapshot = |gw| gateway_batch(&[gw]);
            let route = |name: &str| {
                HashMap::from([(
                    format!("default/{name}"),
                    Arc::new(create_test_tcp_route("default", name, key.clone())),
                )])
            };
            for unavailable in [&unprogrammed, &pending, &rejected] {
                for gateway_first in [true, false] {
                    handler.full_set(&snapshot(unavailable));
                    assert!(!managers.by_listener.contains_key(&key), "no manager before binding");
                    assert_eq!(managers.stats().binding_count, 0);
                    // A missing projection or pending class cannot construct a startup service.
                    // Bind a healthy service first, then reject it before any route arrives.
                    let skipped =
                        unavailable.spec.listeners.is_none() || unavailable.spec.shared_listener_admission_pending;
                    let bound = if skipped {
                        handler.full_set(&snapshot(&gateway));
                        let bound = register(&key, &gateway);
                        handler.full_set(&snapshot(unavailable));
                        bound
                    } else {
                        register(&key, unavailable)
                    };
                    managers.full_set(&HashMap::new());
                    assert_eq!(managers.stats().binding_keys, std::slice::from_ref(&key));
                    assert!(Arc::ptr_eq(&bound, &managers.get_or_create_listener_manager(&key)));
                    handler.full_set(&snapshot(&gateway));
                    managers.full_set(&route("old"));
                    let old = Arc::downgrade(&bound.load_route_table().match_route().unwrap().0);

                    if gateway_first {
                        handler.partial_update(HashMap::new(), snapshot(unavailable), HashSet::new());
                        assert!(bound.load_route_table().match_route().is_none());
                        managers.partial_update(HashMap::new(), HashMap::new(), HashSet::from(["default/old".into()]));
                    } else {
                        managers.full_set(&HashMap::new());
                        handler.full_set(&snapshot(unavailable));
                    }
                    assert!(get_listener_gateway_info_store().get(&key).is_empty());
                    handler.full_set(&snapshot(unavailable));
                    assert!(old.upgrade().is_none());
                    assert_eq!(bound.load_route_table().route_count(), 0);
                    assert!(managers.by_listener.contains_key(&key));
                    if gateway_first {
                        handler.full_set(&snapshot(&gateway));
                        managers.partial_update(route("replacement"), HashMap::new(), HashSet::new());
                    } else {
                        managers.full_set(&route("replacement"));
                        assert!(bound.load_route_table().match_route().is_none());
                        handler.partial_update(HashMap::new(), snapshot(&gateway), HashSet::new());
                    }
                    assert!(Arc::ptr_eq(&bound, &managers.get_or_create_listener_manager(&key)));
                    assert_eq!(
                        bound.load_route_table().match_route().unwrap().0.key_name(),
                        "default/replacement"
                    );

                    handler.full_set(&snapshot(unavailable));
                    managers.full_set(&HashMap::new());
                    assert!(managers.by_listener.contains_key(&key));
                    handler.partial_update(
                        HashMap::new(),
                        HashMap::new(),
                        HashSet::from(["default/test-gateway".into()]),
                    );
                    assert!(!managers.by_listener.contains_key(&key));
                    assert!(managers.stats().binding_keys.is_empty());
                    assert_eq!(bound.load_route_table().route_count(), 0);
                }
            }
        },
    )
    .await;
}

#[tokio::test]
async fn pending_peer_cannot_break_tcp_recovery_or_inherit_the_socket() {
    use edgion_common::conf_sync::traits::ConfHandler;
    crate::test_subprocess::assert_in_subprocess_async(
        "routes::tcp::routes_mgr::tests",
        "pending_peer_cannot_break_tcp_recovery_or_inherit_the_socket",
        "EDGION_PENDING_TCP_RECOVERY_CHILD",
        "admission",
        || async {
            let handler = crate::runtime::create_gateway_handler();
            let managers = get_global_tcp_route_managers();
            let key = make_listener_key(9141, "TCP");
            let mut a = tcp_gateway("test-gateway");
            a.metadata.uid = Some("original".into());
            let rejected = rejected_projection(&a);
            let mut peer = tcp_gateway("pending");
            peer.spec.gateway_class_name = "missing-target".into();
            peer.spec.shared_listener_admission_pending = true;
            let route = HashMap::from([(
                "default/echo".into(),
                Arc::new(create_test_tcp_route("default", "echo", key.clone())),
            )]);
            for peer_first in [false, true] {
                for remove_route in [false, true] {
                    handler.full_set(&gateway_batch(&[&a]));
                    let bound = register(&key, &a);
                    managers.full_set(&route);
                    assert!(bound.load_route_table().match_route().is_some());
                    if peer_first {
                        handler.partial_update(gateway_batch(&[&peer]), HashMap::new(), HashSet::new());
                        assert!(bound.load_route_table().match_route().is_some());
                    }
                    handler.partial_update(HashMap::new(), gateway_batch(&[&rejected]), HashSet::new());
                    if !peer_first {
                        handler.partial_update(gateway_batch(&[&peer]), HashMap::new(), HashSet::new());
                    }
                    let check = || {
                        assert_eq!(managers.stats().binding_count, 1);
                        assert!(Arc::ptr_eq(&bound, &managers.get_or_create_listener_manager(&key)));
                        assert!(bound.load_route_table().match_route().is_none());
                    };
                    check();
                    if remove_route {
                        managers.partial_update(HashMap::new(), HashMap::new(), HashSet::from(["default/echo".into()]));
                    }
                    handler.full_set(&gateway_batch(&[&rejected, &peer]));
                    handler.partial_update(HashMap::new(), gateway_batch(&[&peer]), HashSet::new());
                    check();
                    handler.partial_update(
                        HashMap::new(),
                        HashMap::new(),
                        HashSet::from(["default/pending".into()]),
                    );
                    check();
                    handler.full_set(&gateway_batch(&[&a]));
                    if remove_route {
                        check();
                        managers.full_set(&route);
                    }
                    assert!(bound.load_route_table().match_route().is_some());
                    handler.full_set(&gateway_batch(&[&rejected, &peer]));
                    check();
                    handler.full_set(&gateway_batch(&[&peer]));
                    assert_eq!(managers.stats().binding_count, 0);
                    assert!(bound.load_route_table().match_route().is_none());
                    managers.full_set(&HashMap::new());
                }
            }
        },
    )
    .await;
}

#[tokio::test]
async fn tcp_binding_requires_continuous_ownership_even_with_a_stale_route() {
    use edgion_common::conf_sync::traits::ConfHandler;
    use edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP;

    crate::test_subprocess::assert_in_subprocess_async(
        "routes::tcp::routes_mgr::tests",
        "tcp_binding_requires_continuous_ownership_even_with_a_stale_route",
        "EDGION_TCP_CONTINUITY_CHILD",
        "tcp",
        || async {
            let handler = crate::runtime::create_gateway_handler();
            let managers = get_global_tcp_route_managers();
            let key = make_listener_key(9141, "TCP");
            let mut gateway = tcp_gateway("test-gateway");
            gateway.metadata.uid = Some("original".into());
            let active = gateway_batch(&[&gateway]);
            let rejected = gateway_batch(&[&rejected_projection(&gateway)]);
            managers.full_set(&HashMap::from([(
                "default/route".into(),
                Arc::new(create_test_tcp_route("default", "route", key.clone())),
            )]));
            let start = || {
                handler.full_set(&active);
                let bound = register(&key, &gateway);
                assert!(bound.load_route_table().match_route().is_some());
                bound
            };
            let detached = |bound: Arc<TcpPortRouteManager>| {
                assert_eq!(managers.stats().binding_count, 0);
                assert_eq!(managers.stats().route_cache, 1);
                assert_eq!(bound.load_route_table().route_count(), 0);
                handler.full_set(&active);
                let current = managers.get_or_create_listener_manager(&key);
                assert!(!Arc::ptr_eq(&bound, &current));
                assert!(current.load_route_table().match_route().is_some());
                assert!(bound.load_route_table().match_route().is_none());
            };

            for suspended in [false, true] {
                let bind = || {
                    let bound = start();
                    if suspended {
                        handler.full_set(&rejected);
                        assert_eq!(managers.stats().binding_count, 1);
                    }
                    bound
                };
                let bound = bind();
                handler.full_set(&HashMap::new());
                detached(bound);
                let bound = bind();
                handler.full_set_after_deletes(&active, &|name| name == "default/test-gateway");
                detached(bound);
                let bound = bind();
                handler.partial_update(active.clone(), HashMap::new(), HashSet::new());
                detached(bound);
                for uid in [None, Some("replacement".into())] {
                    let bound = bind();
                    let mut changed = gateway.clone();
                    changed.metadata.uid = uid;
                    handler.full_set(&gateway_batch(&[&changed]));
                    detached(bound);
                }
                let bound = bind();
                handler.full_set(&gateway_batch(&[&tcp_gateway("other")]));
                detached(bound);
            }

            let mut changed_class = gateway.clone();
            changed_class.spec.gateway_class_name = "other".into();
            let mut explicit = gateway.clone();
            explicit.metadata.annotations = Some([(LOCAL_BIND_IP.into(), "0.0.0.0".into())].into());
            let mut moved = gateway.clone();
            moved.spec.listeners.as_mut().unwrap()[0].port += 1;
            for changed in [changed_class, explicit, moved] {
                let bound = start();
                handler.full_set(&rejected);
                handler.full_set(&gateway_batch(&[&changed]));
                detached(bound);
            }

            let mut stale = rejected_projection(&gateway);
            stale.metadata.generation = Some(2);
            let mut missing = rejected_projection(&gateway);
            missing.status = missing.spec.current_status.take();
            let mut ambiguous = rejected_projection(&gateway);
            let status = ambiguous.spec.current_status.as_mut().unwrap();
            status.conditions.as_mut().unwrap().extend_from_within(..);
            for invalid in [stale, missing, ambiguous] {
                let bound = start();
                handler.full_set(&gateway_batch(&[&invalid]));
                detached(bound);
            }
        },
    )
    .await;
}

#[tokio::test]
async fn tcp_binding_tracks_a_conflicted_handoff_but_not_a_pending_claim() {
    crate::test_subprocess::assert_in_subprocess_async(
        "routes::tcp::routes_mgr::tests",
        "tcp_binding_tracks_a_conflicted_handoff_but_not_a_pending_claim",
        "EDGION_TCP_HANDOFF_CHILD",
        "tcp",
        || async {
            let handler = crate::runtime::create_gateway_handler();
            let managers = get_global_tcp_route_managers();
            let key = make_listener_key(9141, "TCP");
            let a = tcp_gateway("first");
            let mut b = tcp_gateway("second");
            b.spec.gateway_class_name = "second-class".into();
            let conflicted = |mut gateway: Gateway| {
                let status = gateway.spec.current_status.as_mut().unwrap();
                let condition = &mut status.listeners.as_mut().unwrap()[0].conditions[0];
                condition.type_ = "Conflicted".into();
                condition.reason = "ProtocolConflict".into();
                gateway
            };
            handler.full_set(&gateway_batch(&[&a]));
            let bound = register(&key, &a);
            handler.full_set(&gateway_batch(&[&conflicted(a.clone()), &conflicted(b.clone())]));
            assert!(get_listener_gateway_info_store().get(&key).is_empty());
            handler.full_set(&gateway_batch(&[&b]));
            // A rejection of B can recover only if registration followed the handoff.
            handler.full_set(&gateway_batch(&[&rejected_projection(&b)]));
            handler.full_set(&gateway_batch(&[&b]));
            assert!(Arc::ptr_eq(&bound, &managers.get_or_create_listener_manager(&key)));
            let mut pending = a.clone();
            pending.spec.shared_listener_admission_pending = true;
            handler.full_set(&gateway_batch(&[&b, &pending]));
            handler.full_set(&gateway_batch(&[&a]));
            assert_eq!(managers.stats().binding_count, 0);
            assert!(!Arc::ptr_eq(&bound, &managers.get_or_create_listener_manager(&key)));

            // After A leaves during a conflict, its name cannot make a later
            // pending-only A a continuing owner when B leaves.
            let original = register(&key, &a);
            let conflict = conflicted(b);
            handler.full_set(&gateway_batch(&[&a, &conflict]));
            handler.full_set(&gateway_batch(&[&conflict]));
            handler.full_set(&gateway_batch(&[&conflict, &pending]));
            assert_eq!(managers.stats().binding_count, 1);
            handler.full_set(&gateway_batch(&[&pending]));
            assert_eq!(managers.stats().binding_count, 0);
            handler.full_set(&gateway_batch(&[&a]));
            assert!(!Arc::ptr_eq(&original, &managers.get_or_create_listener_manager(&key)));

            // A new explicit wildcard can alias A's inherited logical key.
            // Do not send traffic to either ambiguous owner or detach A.
            use edgion_common::conf_sync::traits::ConfHandler;
            use edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP;
            let a = tcp_gateway("test-gateway");
            let mut alias = tcp_gateway("alias");
            alias.metadata.annotations = Some([(LOCAL_BIND_IP.into(), "0.0.0.0".into())].into());
            handler.full_set(&gateway_batch(&[&a]));
            let bound = register(&key, &a);
            let route = HashMap::from([(
                "default/echo".into(),
                Arc::new(create_test_tcp_route("default", "echo", key.clone())),
            )]);
            managers.full_set(&route);
            assert!(bound.load_route_table().match_route().is_some());
            for original in [a.clone(), conflicted(a.clone())] {
                handler.full_set(&gateway_batch(&[&original, &alias]));
                assert!(get_listener_gateway_info_store().get(&key).is_empty());
                managers.partial_update(HashMap::new(), route.clone(), HashSet::new());
                assert!(bound.load_route_table().match_route().is_none());
                handler.full_set(&gateway_batch(&[&a]));
                assert!(bound.load_route_table().match_route().is_some());
            }
            handler.full_set(&gateway_batch(&[&alias]));
            assert!(bound.load_route_table().match_route().is_none());
            assert_eq!(managers.stats().binding_count, 0);
        },
    )
    .await;
}

#[tokio::test]
async fn tcp_startup_registration_requires_the_selected_publication() {
    use edgion_common::conf_sync::traits::ConfHandler;
    use std::sync::Barrier;

    crate::test_subprocess::assert_in_subprocess_async(
        "routes::tcp::routes_mgr::tests",
        "tcp_startup_registration_requires_the_selected_publication",
        "EDGION_TCP_STARTUP_CHILD",
        "tcp",
        || async {
            let handler = crate::runtime::create_gateway_handler();
            let managers = get_global_tcp_route_managers();
            let gateway = tcp_gateway("test-gateway");
            let key = make_listener_key(9141, "TCP");
            let addr = ([0, 0, 0, 0], 9141).into();
            let inventory = get_listener_gateway_info_store();
            for next in [Some(tcp_gateway("other")), Some(rejected_projection(&gateway)), None] {
                handler.full_set(&gateway_batch(&[&gateway]));
                let barrier = Barrier::new(2);
                let result = std::thread::scope(|threads| {
                    let startup = threads.spawn(|| {
                        let selected = inventory.snapshot();
                        barrier.wait();
                        barrier.wait();
                        managers.register_listener(&key, addr, &gateway, &selected)
                    });
                    barrier.wait();
                    if let Some(next) = &next {
                        handler.full_set(&gateway_batch(&[next]));
                    }
                    managers.full_set(&HashMap::new());
                    barrier.wait();
                    startup.join().unwrap()
                });
                if next.is_some() {
                    assert!(result.is_err());
                    assert_eq!(managers.stats().binding_count, 0);
                } else {
                    let bound = result.unwrap();
                    assert!(managers
                        .register_listener(&key, addr, &gateway, &inventory.snapshot())
                        .is_err());
                    assert!(Arc::ptr_eq(&bound, &managers.get_or_create_listener_manager(&key)));
                }
            }

            let mut unbound = tcp_gateway("unbound");
            for port in 9200..9210 {
                unbound.spec.listeners.as_mut().unwrap()[0].port = port;
                handler.full_set(&gateway_batch(&[&gateway, &unbound]));
                handler.full_set(&gateway_batch(&[&gateway, &rejected_projection(&unbound)]));
                let stats = managers.stats();
                assert_eq!(stats.binding_keys, std::slice::from_ref(&key));
                assert_eq!(stats.listener_count, 1);
            }
            handler.full_set(&HashMap::new());
            let stats = managers.stats();
            assert_eq!(stats.binding_count, 0);
            assert!(stats.binding_keys.is_empty());
            assert_eq!(stats.listener_count, 0);
            assert_eq!(stats.total_routes_in_tables, 0);
        },
    )
    .await;
}
