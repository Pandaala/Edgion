use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

fn addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)
}

fn key(port: u16) -> ConflictKey {
    make_conflict_key(addr(port), "HTTP")
}

#[test]
fn conflict_messages_are_stable_across_registration_order() {
    let manager = ListenerPortManager::new();
    let mut listeners = vec![
        ("z-http".to_string(), key(80), None),
        ("a-tcp".to_string(), key(80), None),
        ("m-tls".to_string(), key(80), None),
    ];
    let expected = HashMap::from(
        [
            (
                "a-tcp".to_string(),
                "Socket 0.0.0.0:80: conflicts with: m-tls, z-http".to_string(),
            ),
            (
                "m-tls".to_string(),
                "Socket 0.0.0.0:80: conflicts with: a-tcp, z-http".to_string(),
            ),
            (
                "z-http".to_string(),
                "Socket 0.0.0.0:80: conflicts with: a-tcp, m-tls".to_string(),
            ),
        ]
        .map(|(name, message)| {
            (
                name,
                ListenerConflict {
                    protocol_conflict: false,
                    message,
                },
            )
        }),
    );
    for round in 0..12 {
        listeners.rotate_left(1);
        if round % 2 == 0 {
            listeners.reverse();
        }
        manager.register_gateway("default/gateway", &listeners);
        assert_eq!(manager.detect_conflicts("default/gateway"), expected);
    }
    manager.unregister_gateway("default/gateway");
    assert_eq!(manager.stats(), (0, 0));
}

#[test]
fn test_make_conflict_key() {
    assert_eq!(key(80), make_conflict_key(addr(80), "http"));
    assert_eq!(key(80).socket, make_conflict_key(addr(80), "TCP").socket);
    assert_ne!(key(80).socket, make_conflict_key(addr(80), "udp").socket);
    assert_ne!(key(80).socket, key(443).socket);

    // Custom IP address
    let custom = SocketAddr::new("192.168.1.1".parse::<IpAddr>().unwrap(), 8080);
    assert_ne!(make_conflict_key(custom, "HTTP").socket, key(8080).socket);
}

#[test]
fn test_hostnames_conflict_fn() {
    // Both wildcard (None) → conflict
    assert!(hostnames_conflict(None, None));

    // Wildcard vs concrete → no conflict (overlapping but not identical)
    assert!(!hostnames_conflict(None, Some("example.com")));
    assert!(!hostnames_conflict(Some("example.com"), None));

    // Exact match → conflict
    assert!(hostnames_conflict(Some("example.com"), Some("example.com")));

    // Different concrete hostnames → no conflict
    assert!(!hostnames_conflict(Some("api.example.com"), Some("web.example.com")));

    // Wildcard pattern vs concrete → no conflict (overlapping but not identical)
    assert!(!hostnames_conflict(Some("*.example.com"), Some("foo.example.com")));
    assert!(!hostnames_conflict(Some("foo.example.com"), Some("*.example.com")));

    // Different wildcard patterns → no conflict
    assert!(!hostnames_conflict(Some("*.example.com"), Some("*.bar.example.com")));
    assert!(!hostnames_conflict(Some("*.foo.com"), Some("*.bar.com")));

    // Same wildcard pattern → conflict
    assert!(hostnames_conflict(Some("*.example.com"), Some("*.example.com")));
}

#[test]
fn test_register_and_unregister() {
    let manager = ListenerPortManager::new();

    manager.register_gateway(
        "default/gateway-a",
        &[
            ("http".to_string(), key(80), None),
            ("https".to_string(), key(443), Some("example.com".to_string())),
        ],
    );

    manager.register_gateway("default/gateway-b", &[("http".to_string(), key(80), None)]);

    let (sockets, gateways) = manager.stats();
    assert_eq!(gateways, 2);
    assert_eq!(sockets, 2); // "0.0.0.0:80" and "0.0.0.0:443"

    manager.unregister_gateway("default/gateway-a");

    let (sockets, gateways) = manager.stats();
    assert_eq!(gateways, 1);
    assert_eq!(sockets, 1);
}

#[test]
fn test_conflict_same_socket_same_hostname() {
    let manager = ListenerPortManager::new();

    manager.register_gateway(
        "default/gw",
        &[
            ("http-1".to_string(), key(80), None),
            ("http-2".to_string(), key(80), None),
        ],
    );

    let conflicts = manager.detect_conflicts("default/gw");
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts.contains_key("http-1"));
    assert!(conflicts.contains_key("http-2"));
}

#[test]
fn test_no_conflict_wildcard_vs_specific() {
    let manager = ListenerPortManager::new();

    // Wildcard (None) vs concrete hostname — overlapping but not identical, no conflict
    manager.register_gateway(
        "default/gw",
        &[
            ("catchall".to_string(), key(443), None),
            ("specific".to_string(), key(443), Some("api.example.com".to_string())),
        ],
    );

    assert!(manager.detect_conflicts("default/gw").is_empty());
}

#[test]
fn test_no_conflict_wildcard_pattern_vs_concrete() {
    let manager = ListenerPortManager::new();

    // *.example.com vs foo.example.com — overlapping but not identical, no conflict
    manager.register_gateway(
        "default/gw",
        &[
            ("wild".to_string(), key(443), Some("*.example.com".to_string())),
            ("concrete".to_string(), key(443), Some("foo.example.com".to_string())),
        ],
    );

    assert!(manager.detect_conflicts("default/gw").is_empty());
}

#[test]
fn test_conflict_same_wildcard_pattern() {
    let manager = ListenerPortManager::new();

    // Two listeners with identical wildcard pattern → conflict
    manager.register_gateway(
        "default/gw",
        &[
            ("wild-1".to_string(), key(443), Some("*.example.com".to_string())),
            ("wild-2".to_string(), key(443), Some("*.example.com".to_string())),
        ],
    );

    let conflicts = manager.detect_conflicts("default/gw");
    assert_eq!(conflicts.len(), 2);
}

#[test]
fn test_no_conflict_different_hostnames() {
    let manager = ListenerPortManager::new();

    // Different concrete hostnames on same socket address — no conflict
    manager.register_gateway(
        "default/gw",
        &[
            ("api".to_string(), key(443), Some("api.example.com".to_string())),
            ("web".to_string(), key(443), Some("web.example.com".to_string())),
        ],
    );

    assert!(manager.detect_conflicts("default/gw").is_empty());
}

#[test]
fn test_no_conflict_cross_gateway() {
    let manager = ListenerPortManager::new();

    manager.register_gateway("default/gw-a", &[("https".to_string(), key(443), None)]);
    manager.register_gateway("default/gw-b", &[("https".to_string(), key(443), None)]);

    assert!(manager.detect_conflicts("default/gw-a").is_empty());
    assert!(manager.detect_conflicts("default/gw-b").is_empty());
}

#[test]
fn test_no_conflict_different_ports() {
    let manager = ListenerPortManager::new();

    manager.register_gateway(
        "default/gw",
        &[
            ("http".to_string(), key(80), None),
            ("https".to_string(), key(443), None),
        ],
    );

    assert!(manager.detect_conflicts("default/gw").is_empty());
}

#[test]
fn test_conflict_tcp_and_http_same_socket() {
    let manager = ListenerPortManager::new();

    // TCP and HTTP on the same (ip, port) share the same OS socket → same conflict key → conflict
    manager.register_gateway(
        "default/gw",
        &[
            ("tcp-80".to_string(), make_conflict_key(addr(80), "TCP"), None),
            ("http-80".to_string(), key(80), Some("a.example.com".into())),
        ],
    );

    let conflicts = manager.detect_conflicts("default/gw");
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts.contains_key("tcp-80"));
    assert!(conflicts.contains_key("http-80"));
    assert!(conflicts.values().all(|conflict| conflict.protocol_conflict));
}

#[test]
fn test_re_register_clears_old() {
    let manager = ListenerPortManager::new();

    manager.register_gateway("default/gw", &[("http".to_string(), key(80), None)]);
    manager.register_gateway("default/gw", &[]);

    let (sockets, gateways) = manager.stats();
    assert_eq!(gateways, 0);
    assert_eq!(sockets, 0);
}

#[test]
fn test_clear() {
    let manager = ListenerPortManager::new();
    manager.register_gateway("default/gw", &[("http".to_string(), key(80), None)]);
    manager.clear();
    let (sockets, gateways) = manager.stats();
    assert_eq!(sockets, 0);
    assert_eq!(gateways, 0);
}

#[test]
fn test_no_conflict_wildcard_and_two_concretes() {
    let manager = ListenerPortManager::new();

    // Wildcard + two concretes — all different hostnames, no conflicts
    manager.register_gateway(
        "default/gw",
        &[
            ("catchall".to_string(), key(443), None),
            ("api".to_string(), key(443), Some("api.example.com".to_string())),
            ("web".to_string(), key(443), Some("web.example.com".to_string())),
        ],
    );

    assert!(manager.detect_conflicts("default/gw").is_empty());
}

#[test]
fn test_conflict_two_wildcards_and_concrete() {
    let manager = ListenerPortManager::new();

    // Two wildcard (None) listeners → conflict with each other; concrete is fine
    manager.register_gateway(
        "default/gw",
        &[
            ("catchall-1".to_string(), key(443), None),
            ("catchall-2".to_string(), key(443), None),
            ("api".to_string(), key(443), Some("api.example.com".to_string())),
        ],
    );

    let conflicts = manager.detect_conflicts("default/gw");
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts.contains_key("catchall-1"));
    assert!(conflicts.contains_key("catchall-2"));
    assert!(!conflicts.contains_key("api"));
}

fn shared_gateway(name: &str, redirect: bool) -> Gateway {
    serde_json::from_value(serde_json::json!({"metadata":{"name":name,"namespace":"test","annotations":{"edgion.io/http-to-https-redirect":redirect.to_string()}},
        "spec":{"gatewayClassName":"shared","listeners":[{"name":"http","port":8080,"protocol":"HTTP","hostname":format!("{name}.example.com")} ]}})).unwrap()
}

#[test]
fn shared_tcp_bind_move_notifies_all_peers_beyond_the_diagnostic_sample() {
    let manager = ListenerPortManager::new();
    let eligible = HashSet::from(["tcp".to_string()]);
    let tcp = |name: &str, port: u16| -> Gateway {
        serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "test", "name": name},
            "spec": {"gatewayClassName": "shared", "listeners": [{"name": "tcp", "protocol": "TCP", "port": port}]}
        }))
        .unwrap()
    };
    let mut peers = HashSet::new();
    for name in ["z", "c", "b", "d", "a"] {
        let gateway = tcp(name, 8080);
        manager.replace_shared_listeners(&gateway, &eligible, None);
        assert_eq!(manager.published_shared_dependents(&gateway.key_name()), peers);
        peers.insert(gateway.key_name());
    }
    let moving = tcp("moving", 8080);
    let rejected = manager.replace_shared_listeners(&moving, &eligible, None);
    assert_eq!(rejected["tcp"].omitted, 1);
    assert_eq!(rejected["tcp"].blockers[0].gateway_key, "test/a");
    assert_eq!(manager.published_shared_dependents("test/moving"), peers);
    assert_eq!(manager.shared_stats().blocker_references, 0);
    manager.replace_shared_listeners(&moving, &eligible, None);
    assert!(manager.published_shared_dependents("test/moving").is_empty());

    let other = tcp("other", 9090);
    manager.replace_shared_listeners(&other, &eligible, None);
    assert!(manager.published_shared_dependents("test/other").is_empty());
    peers.insert(other.key_name());
    let moved = tcp("moving", 9090);
    let rejected = manager.replace_shared_listeners(&moved, &eligible, None);
    assert_eq!(rejected["tcp"].blockers[0].gateway_key, "test/other");
    assert_eq!(manager.published_shared_dependents("test/moving"), peers);
    assert_eq!(manager.remove_shared_gateway(&moved), HashSet::from([other.key_name()]));
    for name in ["z", "c", "b", "d", "a"] {
        manager.remove_shared_gateway(&tcp(name, 8080));
    }
    manager.remove_shared_gateway(&other);
    let stats = manager.shared_stats();
    assert_eq!((stats.groups, stats.members, stats.pending_publications), (0, 0, 0));
}

#[test]
fn same_http_key_enforces_policy_and_tracks_owners_across_bind_representations() {
    for owner_explicit in [false, true] {
        let make = |name, explicit, redirect| {
            let mut gateway = shared_gateway(name, redirect);
            if explicit {
                gateway.metadata.annotations.as_mut().unwrap().insert(
                    edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP.into(),
                    "0.0.0.0".into(),
                );
            }
            gateway
        };
        let owner = make("owner", owner_explicit, false);
        let peer = make("peer", !owner_explicit, true);
        let compatible = make("compatible", !owner_explicit, false);
        let manager = ListenerPortManager::new();
        let eligible = HashSet::from(["http".into()]);
        assert!(manager.replace_shared_listeners(&owner, &eligible, None).is_empty());
        manager.published_shared_dependents("test/owner");
        let rejected = manager.replace_shared_listeners(&peer, &eligible, None);
        assert!(matches!(
            rejected["http"].conflict,
            SharedConflict::ServicePolicy("serviceMode")
        ));
        assert_eq!(rejected["http"].blockers[0].gateway_key, "test/owner");
        assert!(manager
            .replace_shared_listeners(&compatible, &eligible, None)
            .is_empty());
        assert_eq!(
            manager.published_shared_dependents("test/compatible"),
            HashSet::from(["test/peer".to_string()])
        );
        assert_eq!(
            manager.replace_shared_listeners(&peer, &eligible, None)["http"]
                .blockers
                .len(),
            2
        );
        assert_eq!(
            manager.remove_shared_gateway(&compatible),
            HashSet::from(["test/peer".to_string()])
        );
        assert_eq!(
            manager.replace_shared_listeners(&peer, &eligible, None)["http"]
                .blockers
                .len(),
            1
        );
        assert_eq!(
            manager.remove_shared_gateway(&owner),
            HashSet::from(["test/peer".to_string()])
        );
        assert!(manager.replace_shared_listeners(&peer, &eligible, None).is_empty());
        assert_eq!(manager.shared_stats().blocker_references, 0);
    }
}

#[test]
fn a_new_local_protocol_requeues_a_peer_blocked_by_the_other_bind_representation() {
    let manager = ListenerPortManager::new();
    let http = HashSet::from(["http".into()]);
    let owner = shared_gateway("owner", false);
    let mut peer = shared_gateway("peer", true);
    peer.metadata.annotations.as_mut().unwrap().insert(
        edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP.into(),
        "0.0.0.0".into(),
    );
    let stream = serde_json::from_value(serde_json::json!({
        "metadata": {"name":"stream", "namespace":"test", "annotations":{"edgion.io/local-bind-ip":"0.0.0.0"}},
        "spec":{"gatewayClassName":"shared","listeners":[{"name":"tcp","port":8080,"protocol":"TCP"}]}
    }))
    .unwrap();
    assert!(manager.replace_shared_listeners(&owner, &http, None).is_empty());
    manager.published_shared_dependents("test/owner");
    let rejected = manager.replace_shared_listeners(&peer, &http, None);
    assert!(matches!(rejected["http"].conflict, SharedConflict::ServicePolicy(_)));
    assert!(manager
        .replace_shared_listeners(&stream, &HashSet::from(["tcp".into()]), None)
        .is_empty());
    let queued = manager.published_shared_dependents("test/stream");
    assert_eq!(queued.len(), 1);
    assert_eq!(queued, HashSet::from(["test/peer".to_string()]));
    let rejected = manager.replace_shared_listeners(&peer, &http, None);
    assert!(matches!(rejected["http"].conflict, SharedConflict::Protocol));
    assert_eq!(rejected["http"].blockers[0].gateway_key, "test/stream");
    assert_eq!(
        manager.remove_shared_gateway(&stream),
        HashSet::from(["test/peer".to_string()])
    );
    let rejected = manager.replace_shared_listeners(&peer, &http, None);
    assert!(matches!(rejected["http"].conflict, SharedConflict::ServicePolicy(_)));
    assert_eq!(rejected["http"].blockers[0].gateway_key, "test/owner");
}

#[test]
fn omitted_owners_still_trigger_reconciliation() {
    let manager = ListenerPortManager::new();
    let eligible = HashSet::from(["http".into()]);
    for name in ["z", "e", "d", "c", "b", "a"] {
        manager.replace_shared_listeners(&shared_gateway(name, false), &eligible, None);
    }
    let rejected = manager.replace_shared_listeners(&shared_gateway("peer", true), &eligible, None);
    let sample = &rejected["http"];
    assert_eq!(sample.omitted, 2);
    assert_eq!(
        sample
            .blockers
            .iter()
            .map(|b| b.gateway_key.as_str())
            .collect::<Vec<_>>(),
        ["test/a", "test/b", "test/c", "test/d"]
    );
    assert_eq!(manager.shared_stats().blocker_references, 6);
    assert_eq!(
        manager.remove_shared_gateway(&shared_gateway("z", false)),
        HashSet::from(["test/peer".to_string()])
    );
}

#[test]
fn shared_compatible_group_replaces_all_blockers_and_recovers_on_member_delete() {
    let manager = ListenerPortManager::new();
    let eligible = HashSet::from(["http".into()]);
    let a = shared_gateway("a", false);
    let b = shared_gateway("b", true);
    let c = shared_gateway("c", false);
    assert!(manager.replace_shared_listeners(&a, &eligible, None).is_empty());
    manager.published_shared_dependents("test/a");
    assert_eq!(
        manager.replace_shared_listeners(&b, &eligible, None)["http"]
            .blockers
            .len(),
        1
    );
    assert!(manager.replace_shared_listeners(&c, &eligible, None).is_empty());
    assert_eq!(
        manager.published_shared_dependents("test/c"),
        HashSet::from(["test/b".to_string()])
    );
    assert_eq!(
        manager.replace_shared_listeners(&b, &eligible, None)["http"]
            .blockers
            .len(),
        2
    );
    assert_eq!(manager.shared_stats().blocker_references, 2);
    assert_eq!(manager.remove_shared_gateway(&a), HashSet::from(["test/b".to_string()]));
    assert_eq!(
        manager.replace_shared_listeners(&b, &eligible, None)["http"].blockers[0].gateway_key,
        "test/c"
    );
    assert_eq!(manager.shared_stats().blocker_keys, vec!["test/c"]);
    assert_eq!(manager.remove_shared_gateway(&c), HashSet::from(["test/b".to_string()]));
    assert!(manager.replace_shared_listeners(&b, &eligible, None).is_empty());
    assert_eq!(manager.shared_stats().blocked_gateways, 0);
    manager.published_shared_dependents("test/b");
    assert!(manager.replace_shared_listeners(&b, &eligible, None).is_empty());
    assert!(manager.published_shared_dependents("test/b").is_empty());
    manager.clear();
    let stats = manager.shared_stats();
    assert_eq!(
        (
            stats.groups,
            stats.members,
            stats.pending_publications,
            stats.blocker_references
        ),
        (0, 0, 0, 0)
    );
    assert!(stats.gateway_keys.is_empty());
    assert!(stats.blocker_keys.is_empty());
    assert!(stats.group_keys.is_empty());
    assert!(stats.pending_gateway_keys.is_empty());
    assert!(stats.blocked_keys.is_empty());
}

#[test]
fn shared_arbitration_is_processing_order_local_and_cross_class() {
    let manager = ListenerPortManager::new();
    let eligible = HashSet::from(["http".into()]);
    let z = shared_gateway("z", true);
    let mut a = shared_gateway("a", false);
    assert!(manager.replace_shared_listeners(&z, &eligible, None).is_empty());
    assert_eq!(
        manager.replace_shared_listeners(&a, &eligible, None)["http"].blockers[0].gateway_key,
        "test/z"
    );
    a.spec.gateway_class_name = "other".into();
    assert_eq!(
        manager.replace_shared_listeners(&a, &eligible, None)["http"].blockers[0].gateway_key,
        "test/z"
    );
    assert_eq!(manager.remove_shared_gateway(&z), HashSet::from(["test/a".to_string()]));
    assert!(manager.replace_shared_listeners(&a, &eligible, None).is_empty());
    let mut compatible = shared_gateway("compatible", false);
    compatible.spec.gateway_class_name = "third".into();
    assert!(manager
        .replace_shared_listeners(&compatible, &eligible, None)
        .is_empty());
    a.metadata
        .annotations
        .as_mut()
        .unwrap()
        .insert("edgion.io/dedicated-gateway-instance".into(), "true".into());
    assert!(manager.replace_shared_listeners(&a, &eligible, None).is_empty());
    assert_eq!(manager.shared_stats().groups, 1);
}

#[test]
fn shared_dependencies_use_canonical_namespace_less_keys() {
    let manager = ListenerPortManager::new();
    let eligible = HashSet::from(["http".into()]);
    let mut a = shared_gateway("a", false);
    a.metadata.namespace = None;
    let mut b = shared_gateway("b", true);
    b.metadata.namespace = None;
    manager.replace_shared_listeners(&a, &eligible, None);
    manager.published_shared_dependents(&a.key_name());
    manager.replace_shared_listeners(&b, &eligible, None);
    assert_eq!(manager.remove_shared_gateway(&a), HashSet::from(["b".to_string()]));
    assert!(manager.replace_shared_listeners(&b, &eligible, None).is_empty());
    manager.published_shared_dependents(&b.key_name());
    assert_eq!(manager.shared_stats().pending_publications, 0);
}

#[test]
fn duplicate_hostname_precedes_policy_and_cannot_choose_policy_for_another_host() {
    let manager = ListenerPortManager::new();
    let eligible = HashSet::from(["http".into()]);
    let mut first = shared_gateway("first", false);
    let mut second = shared_gateway("second", true);
    let sibling = shared_gateway("sibling", true);
    for gw in [&mut first, &mut second] {
        gw.spec.listeners.as_mut().unwrap()[0].hostname = None;
    }
    assert!(manager.replace_shared_listeners(&first, &eligible, None).is_empty());
    let reject = manager.replace_shared_listeners(&second, &eligible, None);
    assert!(matches!(reject["http"].conflict, SharedConflict::Duplicate));
    assert!(manager
        .published_shared_dependents("test/second")
        .contains("test/first"));
    assert!(manager.replace_shared_listeners(&sibling, &eligible, None).is_empty());
    let reject = manager.replace_shared_listeners(&first, &eligible, None);
    assert!(matches!(reject["http"].conflict, SharedConflict::Duplicate));
    assert_eq!(reject["http"].blockers.len(), 1);
    assert_eq!(reject["http"].blockers[0].gateway_key, "test/second");
    assert!(manager.remove_shared_gateway(&second).contains("test/first"));
    assert!(matches!(
        manager.replace_shared_listeners(&first, &eligible, None)["http"].conflict,
        SharedConflict::ServicePolicy(_)
    ));
}

#[test]
fn a_duplicate_sibling_cannot_block_a_healthy_host_in_either_order() {
    let eligible = HashSet::from(["http".into(), "second".into()]);
    for reverse in [false, true] {
        let manager = ListenerPortManager::new();
        let mut a = shared_gateway("a", false);
        let b = shared_gateway("y", true);
        let mut second = b.spec.listeners.as_ref().unwrap()[0].clone();
        second.name = "second".into();
        let listeners = a.spec.listeners.as_mut().unwrap();
        listeners.push(second);
        if reverse {
            listeners.reverse();
        }
        assert!(manager.replace_shared_listeners(&b, &eligible, None).is_empty());
        let rejected = manager.replace_shared_listeners(&a, &eligible, None);
        assert_eq!(rejected.len(), 1);
        assert!(matches!(rejected["second"].conflict, SharedConflict::Duplicate));
        assert!(matches!(
            manager.replace_shared_listeners(&b, &eligible, None)["http"].conflict,
            SharedConflict::Duplicate
        ));
    }
}

#[test]
fn policy_losers_still_conflict_with_each_other_and_recover() {
    let eligible = HashSet::from(["http".into()]);
    let manager = ListenerPortManager::new();
    let c = shared_gateway("x", true);
    let a = shared_gateway("y", false);
    let mut b = a.clone();
    b.metadata.name = Some("b".into());
    assert!(manager.replace_shared_listeners(&c, &eligible, None).is_empty());
    assert!(matches!(
        manager.replace_shared_listeners(&a, &eligible, None)["http"].conflict,
        SharedConflict::ServicePolicy(_)
    ));
    assert!(matches!(
        manager.replace_shared_listeners(&b, &eligible, None)["http"].conflict,
        SharedConflict::Duplicate
    ));
    assert!(manager.published_shared_dependents("test/b").contains("test/y"));
    assert!(matches!(
        manager.replace_shared_listeners(&a, &eligible, None)["http"].conflict,
        SharedConflict::Duplicate
    ));
    assert!(manager.remove_shared_gateway(&b).contains("test/y"));
    // The admitted owner can replay before the duplicate survivor is requeued.
    assert!(manager.replace_shared_listeners(&c, &eligible, None).is_empty());
    assert!(matches!(
        manager.replace_shared_listeners(&a, &eligible, None)["http"].conflict,
        SharedConflict::ServicePolicy(_)
    ));
    assert!(manager.remove_shared_gateway(&c).contains("test/y"));
    assert!(manager.replace_shared_listeners(&a, &eligible, None).is_empty());
}

#[test]
fn shared_listener_policy_compares_config_targets_across_classes() {
    let eligible = HashSet::from(["http".into()]);
    for protocol in ["HTTP", "HTTPS", "TLS"] {
        let make = |name: &str| {
            let mut gateway = shared_gateway(name, false);
            gateway.spec.gateway_class_name = name.into();
            let listener = &mut gateway.spec.listeners.as_mut().unwrap()[0];
            listener.protocol = protocol.into();
            if protocol == "TLS" {
                listener.tls = Some(serde_json::from_value(serde_json::json!({"mode":"Passthrough"})).unwrap());
            }
            gateway
        };
        let owner = make("owner");
        let peer = make("peer");
        for (first, other) in [(None, Some("default")), (Some("default"), None), (Some("a"), Some("b"))] {
            let manager = ListenerPortManager::new();
            assert!(manager.replace_shared_listeners(&owner, &eligible, first).is_empty());
            assert!(manager.replace_shared_listeners(&peer, &eligible, first).is_empty());
            let rejected = manager.replace_shared_listeners(&peer, &eligible, other);
            assert!(matches!(
                rejected["http"].conflict,
                SharedConflict::ServicePolicy("GatewayClass.spec.parametersRef")
            ));
            assert_eq!(
                manager.remove_shared_gateway(&owner),
                HashSet::from(["test/peer".into()])
            );
            assert!(manager.replace_shared_listeners(&peer, &eligible, other).is_empty());
        }
    }
}
