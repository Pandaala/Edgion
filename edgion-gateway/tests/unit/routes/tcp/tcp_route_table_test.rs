use super::*;
use edgion_resources::resources::common::ParentReference;
use edgion_resources::resources::tcp_route::*;
use edgion_resources::ResourceMeta;

fn build_table(units: &HashMap<String, Arc<TcpRouteUnit>>) -> TcpRouteTable {
    let owners: Vec<_> = units
        .values()
        .map(|unit| {
            (
                unit.route().metadata.namespace.as_deref().unwrap(),
                "test-gateway",
                "tcp",
            )
        })
        .collect();
    let _listener = crate::test_current_status::tcp_listener(9000, &owners);
    let index = crate::runtime::get_listener_gateway_info_store()
        .get_index(&edgion_resources::ListenerKey::new(([0, 0, 0, 0], 9000).into(), "TCP"));
    TcpRouteTable::from_units(units, &index)
}

fn create_test_tcp_route(namespace: &str, name: &str, port: u16) -> TCPRoute {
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
                port: Some(port as i32),
            }]),
            rules: Some(vec![]),
            resolved_listeners: Some(vec![edgion_resources::ListenerKey::new(
                ([0, 0, 0, 0], port).into(),
                "TCP",
            )]),
            resolved_listener_attachments: Some(vec![
                crate::test_current_status::listener_grant(
                    namespace,
                    "test-gateway",
                    "tcp",
                    edgion_resources::ListenerKey::new(([0, 0, 0, 0], port).into(), "TCP"),
                )
                .attachment,
            ]),
        },
        status: None,
    })
}

#[test]
fn test_match_route_is_deterministic() {
    // Two routes on the same listener with no creation time. Insert in the
    // order "b/route" then "a/route"; match_route must return "a/route"
    // regardless of HashMap iteration order, proving deterministic build-time selection.
    let route_b = Arc::new(create_test_tcp_route("b", "route", 9000));
    let route_a = Arc::new(create_test_tcp_route("a", "route", 9000));

    let mut units = HashMap::new();
    units.insert(route_b.key_name(), Arc::new(TcpRouteUnit::from_route(route_b).unwrap()));
    units.insert(route_a.key_name(), Arc::new(TcpRouteUnit::from_route(route_a).unwrap()));

    let table = build_table(&units);
    assert_eq!(table.route_count(), 2);
    assert_eq!(table.match_route().unwrap().0.key_name(), "a/route");
}

#[test]
fn tcp_selection_rejects_missing_or_mismatched_attachments() {
    let source = create_test_tcp_route("default", "route", 9000);
    let attachment = source.spec.resolved_listener_attachments.as_ref().unwrap()[0].clone();
    let mut invalid = Vec::new();
    for (namespace, gateway, section, key) in [
        ("other", "test-gateway", "tcp", "0.0.0.0:9000/TCP"),
        ("default", "other", "tcp", "0.0.0.0:9000/TCP"),
        ("default", "test-gateway", "other", "0.0.0.0:9000/TCP"),
        ("default", "test-gateway", "tcp", "0.0.0.0:9001/TCP"),
        ("default", "test-gateway", "tcp", "0.0.0.0:9000/UDP"),
        ("default", "test-gateway", "tcp", "invalid/TCP"),
    ] {
        invalid.push(
            crate::test_current_status::listener_grant(
                namespace,
                gateway,
                section,
                edgion_resources::ListenerKey(key.into()),
            )
            .attachment,
        );
    }
    for projected in [None, Some(vec![]), Some(invalid)] {
        let mut route = source.clone();
        route.spec.resolved_listener_attachments = projected;
        assert!(TcpRouteUnit::from_route(Arc::new(route))
            .unwrap()
            .accepted_attachments()
            .is_empty());
    }
    // A physical key on another address must not qualify even when everything else matches.
    let mut route = source;
    let mut other = attachment;
    other.listener_key = edgion_resources::ListenerKey("127.0.0.1:9000/TCP".into());
    route.spec.resolved_listener_attachments = Some(vec![other]);
    let unit = Arc::new(TcpRouteUnit::from_route(Arc::new(route)).unwrap());
    assert_eq!(unit.accepted_attachments().len(), 1);
    assert!(build_table(&HashMap::from([(unit.key_name(), unit)]))
        .match_route()
        .is_none());
}

#[test]
fn test_empty_table() {
    let table = TcpRouteTable::new();
    assert!(table.match_route().is_none());
    assert_eq!(table.route_count(), 0);
}

#[test]
fn test_resource_key_order_and_snapshot_ownership() {
    let units: HashMap<_, _> = [("a", "z"), ("a-b", "z"), ("b", "a")]
        .into_iter()
        .enumerate()
        .map(|(index, (namespace, name))| {
            let route = Arc::new(create_test_tcp_route(namespace, name, 9000));
            (index.to_string(), Arc::new(TcpRouteUnit::from_route(route).unwrap()))
        })
        .collect();
    let weak_units: Vec<_> = units.values().map(Arc::downgrade).collect();
    let table = build_table(&units);
    assert_eq!(table.match_route().unwrap().0.key_name(), "a-b/z");
    drop(units);
    assert_eq!(table.route_count(), 3);
    assert!(weak_units.iter().all(|unit| unit.upgrade().is_some()));
    assert_eq!(table.match_route().unwrap().0.key_name(), "a-b/z");
    drop(table);
    assert!(weak_units.iter().all(|unit| unit.upgrade().is_none()));
}

#[test]
fn test_equal_resource_keys_preserve_first_input_identity() {
    let units: HashMap<_, _> = (0..8)
        .map(|index| {
            let route = Arc::new(create_test_tcp_route("default", "same", 9000));
            (index.to_string(), Arc::new(TcpRouteUnit::from_route(route).unwrap()))
        })
        .collect();
    let first = units.values().next().unwrap();
    let table = build_table(&units);
    assert!(Arc::ptr_eq(&table.match_route().unwrap().0, first));
    assert_eq!(table.route_count(), 8);

    let empty = build_table(&HashMap::new());
    assert!(empty.match_route().is_none());
    assert_eq!(empty.route_count(), 0);
}

#[test]
fn oldest_route_precedes_name_then_removal_promotes_the_next_route() {
    let mut units = HashMap::new();
    for (name, year) in [("a", 2026), ("z", 2025), ("b", 2026)] {
        let mut route = create_test_tcp_route("default", name, 9000);
        route.metadata.creation_timestamp =
            Some(serde_json::from_value(serde_json::json!(format!("{year}-01-01T00:00:00Z"))).unwrap());
        let unit = Arc::new(TcpRouteUnit::from_route(Arc::new(route)).unwrap());
        units.insert(unit.key_name(), unit);
    }
    let table = build_table(&units);
    assert!(Arc::ptr_eq(&table.match_route().unwrap().0, &units["default/z"]));
    units.remove("default/z");
    let table = build_table(&units);
    assert!(Arc::ptr_eq(&table.match_route().unwrap().0, &units["default/a"]));
}
