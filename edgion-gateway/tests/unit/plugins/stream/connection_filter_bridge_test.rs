use super::*;
use crate::plugins::stream::plugin_generation::{StreamPluginGeneration, StreamStages};
use edgion_resources::resources::plugin_policy::PluginPolicyConfig;

fn listener(port: u16) -> StreamPluginConnectionFilter {
    StreamPluginConnectionFilter::new(ListenerKey::new(([127, 0, 0, 1], port).into(), "TCP"), port)
}

async fn accept_connection_view(view: ConnectionView, addr: Option<&SocketAddr>, port: u16, ordinal: u64) -> bool {
    listener(port).accept_view(view, addr, ordinal).await.is_some()
}

#[test]
fn peer_ip_canonicalization_preserves_native_addresses_and_folds_mapped_ipv4() {
    let ipv4: SocketAddr = "192.0.2.1:443".parse().unwrap();
    let mapped: SocketAddr = "[::ffff:192.0.2.1]:443".parse().unwrap();
    let ipv6: SocketAddr = "[2001:db8::1]:443".parse().unwrap();

    assert_eq!(canonical_peer_ip(&ipv4), "192.0.2.1".parse::<IpAddr>().unwrap());
    assert_eq!(canonical_peer_ip(&mapped), "192.0.2.1".parse::<IpAddr>().unwrap());
    assert_eq!(canonical_peer_ip(&ipv6), "2001:db8::1".parse::<IpAddr>().unwrap());
}

#[tokio::test]
async fn unavailable_policy_denies_even_without_peer_or_attachment() {
    assert!(!accept_connection_view(ConnectionView::Unavailable, None, 18092, 1).await);
    let peer = "10.0.0.1:54321".parse().unwrap();
    assert!(!accept_connection_view(ConnectionView::Unavailable, Some(&peer), 18092, 1).await);
    assert!(accept_connection_view(ConnectionView::Empty, Some(&peer), 18092, 1).await);
}

#[tokio::test]
async fn pinned_connection_views_preserve_port_budgets_and_release() {
    let source = Arc::new(edgion_resources::yaml::from_str(
            "apiVersion: edgion.io/v1\nkind: EdgionStreamPlugins\nmetadata: {name: bridge-generation, namespace: default}\nspec:\n  plugins:\n    - type: ConnectionRateLimit\n      config:\n        perListener: {rate: 1, interval: 1h}\n"
        ).unwrap());
    let mut generation = StreamPluginGeneration::new(source);
    let policy = PluginPolicyConfig::default().compile().unwrap();
    let stages = StreamStages {
        connection: true,
        tls_route: false,
    };
    let view = generation.compile(&policy, stages);
    let weak = Arc::downgrade(&view);
    let peer = "10.0.0.1:54321".parse().unwrap();
    assert!(accept_connection_view(ConnectionView::Ready(Arc::clone(&view)), Some(&peer), 18092, 1).await);
    assert!(!accept_connection_view(ConnectionView::Ready(Arc::clone(&view)), Some(&peer), 18092, 1).await);
    assert!(accept_connection_view(ConnectionView::Ready(Arc::clone(&view)), Some(&peer), 18093, 1).await);
    assert!(!accept_connection_view(ConnectionView::Unavailable, Some(&peer), 18092, 1).await);
    drop(view);
    assert!(weak.upgrade().is_none());
}
#[test]
fn stream_parent_ports_preserve_scope_across_gateway_publications() {
    use crate::plugins::publication::{inputs::GatewayInput, PluginPublisher};
    use crate::routes::{tcp::TcpRouteUnit, udp::UdpRouteUnit};
    use serde_json::json;
    use std::collections::{HashMap, HashSet};

    for (protocol, kind) in [("TCP", "TCPRoute"), ("UDP", "UDPRoute")] {
        let publisher = PluginPublisher::new();
        publisher.replace_gateway_classes(
            ["ready-a", "ready-b"]
                .into_iter()
                .map(|name| {
                    let class = Arc::new(
                        serde_json::from_value(json!({
                            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "GatewayClass",
                            "metadata": {"name": name},
                            "spec": {"controllerName": "edgion.io/gateway-controller"}
                        }))
                        .unwrap(),
                    );
                    (name.into(), class)
                })
                .collect(),
        );
        let gateway = |name: &str, ports: &[i32]| {
            let gateway: edgion_resources::Gateway = crate::test_current_status::from_value(json!({
                "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
                "metadata": {"namespace": "default", "name": name},
                "spec": {"gatewayClassName": format!("ready-{name}"), "listeners": ports.iter().map(|port|
                    json!({"name": format!("stream-{port}"), "port": port, "protocol": protocol})
                ).collect::<Vec<_>>()}
            }))
            .unwrap();
            GatewayInput::from_gateway(&gateway)
        };
        let original = HashMap::from([
            ("default/a".into(), gateway("a", &[8080, 8081])),
            ("default/b".into(), gateway("b", &[8081])),
        ]);
        publisher.replace_gateways(original.clone());
        let route = json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": kind,
            "metadata": {"namespace": "default", "name": "port-owner"},
            "spec": {"resolvedStatusController": "edgion.io/gateway-controller",
                "resolvedListenerAttachments": [
                    {"gatewayNamespace":"default","gatewayName":"a","listenerName":"stream-8080","listenerKey":format!("0.0.0.0:8080/{protocol}")},
                    {"gatewayNamespace":"default","gatewayName":"b","listenerName":"stream-8081","listenerKey":format!("0.0.0.0:8081/{protocol}")}
                ],
                "parentRefs": [{"name": "a", "port": 8080}, {"name": "b", "port": 8081}],
                "rules": [{"backendRefs": [{"name": "svc", "port": 80}]}]}
        });
        let parents: Vec<_> = match kind {
            "TCPRoute" => TcpRouteUnit::from_route(Arc::new(crate::test_current_status::from_value(route).unwrap()))
                .unwrap()
                .accepted_attachments()
                .iter()
                .map(|a| a.parent.clone())
                .collect(),
            "UDPRoute" => UdpRouteUnit::from_route(Arc::new(crate::test_current_status::from_value(route).unwrap()))
                .unwrap()
                .accepted_attachments()
                .iter()
                .map(|a| a.parent.clone())
                .collect(),
            _ => unreachable!(),
        };
        let first_key = ListenerKey::new("0.0.0.0:8080".parse().unwrap(), protocol);
        let shared_key = ListenerKey::new("0.0.0.0:8081".parse().unwrap(), protocol);
        let old = publisher.snapshot();
        let first_scope = resolve_route_scope(&old, &first_key, &parents, "", "default", kind).unwrap();
        let shared_scope = resolve_route_scope(&old, &shared_key, &parents, "", "default", kind).unwrap();
        assert!(Arc::ptr_eq(&first_scope, &old.gateway("default/a").unwrap().scope));
        assert!(Arc::ptr_eq(&shared_scope, &old.gateway("default/b").unwrap().scope));
        assert!(!Arc::ptr_eq(&first_scope, &shared_scope));
        let (first_owner, first_owned_scope) =
            resolve_route_owner_scope(&old, &first_key, &parents, "", "default", kind).unwrap();
        let (shared_owner, shared_owned_scope) =
            resolve_route_owner_scope(&old, &shared_key, &parents, "", "default", kind).unwrap();
        assert_eq!(first_owner.gateway_key(), "default/a");
        assert_eq!(shared_owner.gateway_key(), "default/b");
        assert!(Arc::ptr_eq(&first_scope, &first_owned_scope));
        assert!(Arc::ptr_eq(&shared_scope, &shared_owned_scope));

        // Moving B leaves only A's unreferenced 8081 listener on the shared socket.
        publisher.update_gateways(
            HashMap::from([("default/b".into(), gateway("b", &[9090]))]),
            &HashSet::new(),
        );
        let moved = publisher.snapshot();
        assert!(resolve_route_scope(&moved, &shared_key, &parents, "", "default", kind).is_none());
        let moved_key = ListenerKey::new("0.0.0.0:9090".parse().unwrap(), protocol);
        assert!(resolve_route_scope(&moved, &moved_key, &parents, "", "default", kind).is_none());
        assert!(Arc::ptr_eq(
            &shared_scope,
            &resolve_route_scope(&old, &shared_key, &parents, "", "default", kind).unwrap(),
        ));

        publisher.replace_gateways(original);
        let restored = publisher.snapshot();
        assert!(Arc::ptr_eq(
            &resolve_route_scope(&restored, &shared_key, &parents, "", "default", kind).unwrap(),
            &restored.gateway("default/b").unwrap().scope,
        ));
        assert!(resolve_route_scope(&moved, &shared_key, &parents, "", "default", kind).is_none());
    }
}

#[test]
fn logical_owner_and_policy_are_selected_from_one_publication() {
    use crate::plugins::publication::{inputs::GatewayInput, PluginPublisher};
    use std::collections::{HashMap, HashSet};
    let publisher = PluginPublisher::new();
    let class = Arc::new(edgion_resources::yaml::from_str(
            "apiVersion: gateway.networking.k8s.io/v1\nkind: GatewayClass\nmetadata: {name: ready}\nspec: {controllerName: edgion.io/gateway-controller}"
        ).unwrap());
    publisher.replace_gateway_classes(HashMap::from([("ready".into(), class)]));
    let listener = ListenerKey::new("0.0.0.0:18443".parse().unwrap(), "TLS");
    let input = |name: &str, class: &str| {
        let gateway = crate::test_current_status::from_value(serde_json::json!({
            "metadata": {"namespace":"default", "name":name},
            "spec": {"gatewayClassName":class,"listeners":[{"name":"tls","port":18443,"protocol":"TLS","hostname":"owner.example.com"}]}
        })).unwrap();
        GatewayInput::from_gateway(&gateway)
    };
    publisher.replace_gateways(HashMap::from([
        ("default/a".into(), input("a", "missing")),
        ("default/b".into(), input("b", "ready")),
    ]));
    let parent = |key: &str| ResolvedParentRef {
        gateway_key: key.into(),
        port: None,
        parent_ns: "default".into(),
        section_name: Some("tls".into()),
    };
    let old = publisher.snapshot();
    let b = [parent("default/b")];
    let scope = resolve_route_scope(&old, &listener, &b, "owner.example.com", "default", "TLSRoute").unwrap();
    assert!(resolve_route_scope(
        &old,
        &listener,
        &[parent("default/a")],
        "owner.example.com",
        "default",
        "TLSRoute"
    )
    .is_none());
    assert!(resolve_route_scope(&old, &listener, &b, "other.example.com", "default", "TLSRoute").is_none());
    assert!(resolve_route_scope(&old, &listener, &b, "owner.example.com", "other", "TLSRoute").is_none());
    let mut wrong_section = parent("default/b");
    wrong_section.section_name = Some("other".into());
    assert!(resolve_route_scope(
        &old,
        &listener,
        &[wrong_section],
        "owner.example.com",
        "default",
        "TLSRoute"
    )
    .is_none());
    // A class rebind invalidates new admissions; the old admission remains pinned.
    publisher.update_gateways(
        HashMap::from([("default/b".into(), input("b", "missing"))]),
        &HashSet::new(),
    );
    assert!(resolve_route_scope(
        &publisher.snapshot(),
        &listener,
        &b,
        "owner.example.com",
        "default",
        "TLSRoute"
    )
    .is_none());
    assert!(Arc::ptr_eq(
        &scope,
        &resolve_route_scope(&old, &listener, &b, "owner.example.com", "default", "TLSRoute").unwrap()
    ));
}
#[tokio::test]
async fn listener_annotation_can_be_added_and_removed_after_startup() {
    use crate::plugins::publication::{inputs::GatewayInput, PluginPublisher};
    use std::collections::{HashMap, HashSet};
    let publisher = PluginPublisher::new();
    let gateway: edgion_resources::Gateway = edgion_resources::yaml::from_str(
            "apiVersion: gateway.networking.k8s.io/v1\nkind: Gateway\nmetadata: {name: dynamic, namespace: default}\nspec:\n  gatewayClassName: dynamic\n  listeners: [{name: tcp, port: 18094, protocol: TCP}]"
        ).unwrap();
    let gateway = crate::test_current_status::processed(gateway);
    let class = Arc::new(edgion_resources::yaml::from_str(
            "apiVersion: gateway.networking.k8s.io/v1\nkind: GatewayClass\nmetadata: {name: dynamic}\nspec: {controllerName: edgion.io/gateway-controller}"
        ).unwrap());
    publisher.replace_gateway_classes(HashMap::from([("dynamic".into(), class)]));
    let mut input = GatewayInput::from_gateway(&gateway);
    let key = input.listeners[0].key.clone();
    let peer = "10.0.0.1:54321".parse().unwrap();
    publisher.replace_gateways(HashMap::from([("default/dynamic".into(), input.clone())]));
    assert!(accept_connection_view(publisher.snapshot().connection(&key), Some(&peer), 18094, 1).await);
    input.connection_key = Some("default/dynamic-policy".into());
    publisher.update_gateways(
        HashMap::from([("default/dynamic".into(), input.clone())]),
        &HashSet::new(),
    );
    assert!(!accept_connection_view(publisher.snapshot().connection(&key), Some(&peer), 18094, 1).await);
    let source = Arc::new(edgion_resources::yaml::from_str(
            "apiVersion: edgion.io/v1\nkind: EdgionStreamPlugins\nmetadata: {name: dynamic-policy, namespace: default}\nspec:\n  plugins:\n    - type: IpRestriction\n      config:\n        denyRefs: [{name: dynamic-bridge-blocklist}]"
        ).unwrap());
    publisher.replace_stream_plugins(HashMap::from([("default/dynamic-policy".into(), source)]));
    assert!(accept_connection_view(publisher.snapshot().connection(&key), Some(&peer), 18094, 1).await);
    let list=serde_json::from_value(serde_json::json!({"metadata":{"name":"dynamic-bridge-blocklist","namespace":"default"},"spec":{"data":{"type":"IpList","config":{"items":[{"name":"blocked","cidrs":["10.0.0.0/8"]}]}}}})).unwrap();
    crate::plugins::runtime::edgion_config_data::get_global_edgion_config_data_store()
        .insert_raw_for_test("default/dynamic-bridge-blocklist", Arc::new(list));
    assert!(!accept_connection_view(publisher.snapshot().connection(&key), Some(&peer), 18094, 1).await);
    input.connection_key = None;
    publisher.update_gateways(HashMap::from([("default/dynamic".into(), input)]), &HashSet::new());
    assert!(accept_connection_view(publisher.snapshot().connection(&key), Some(&peer), 18094, 1).await);
    assert_eq!(publisher.snapshot().stats().stream_cached_entries, 0);
}

fn resolve_route_scope(
    publication: &PluginPublication,
    listener: &ListenerKey,
    parents: &[ResolvedParentRef],
    hostname: &str,
    namespace: &str,
    kind: &str,
) -> Option<Arc<PluginScope>> {
    resolve_route_owner_scope(publication, listener, parents, hostname, namespace, kind).map(|(_, scope)| scope)
}

#[tokio::test]
async fn listener_ordinal_reaches_connection_limit() {
    let source = Arc::new(edgion_resources::yaml::from_str(
            "apiVersion: edgion.io/v1\nkind: EdgionStreamPlugins\nmetadata: {name: bridge-conn-limit, namespace: default}\nspec:\n  plugins:\n    - type: ConnectionLimit\n      config:\n        maxConnections: 2\n"
        ).unwrap());
    let mut generation = StreamPluginGeneration::new(source);
    let policy = PluginPolicyConfig::default().compile().unwrap();
    let view = generation.compile(
        &policy,
        StreamStages {
            connection: true,
            tls_route: false,
        },
    );
    let peer = "10.0.0.1:54321".parse().unwrap();
    for (ordinal, admitted) in [(1, true), (2, true), (3, false), (100, false)] {
        assert_eq!(
            accept_connection_view(ConnectionView::Ready(Arc::clone(&view)), Some(&peer), 18095, ordinal).await,
            admitted,
            "ordinal {ordinal}"
        );
    }
}

fn source_view(entries: serde_json::Value, policy: PluginPolicyConfig) -> ConnectionView {
    let source = Arc::new(
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": "source-limit", "namespace": "default"},
            "spec": {"plugins": entries}
        }))
        .unwrap(),
    );
    ConnectionView::Ready(StreamPluginGeneration::new(source).compile(
        &policy.compile().unwrap(),
        StreamStages {
            connection: true,
            tls_route: false,
        },
    ))
}

fn limit_view(max: u64) -> ConnectionView {
    source_view(
        serde_json::json!([{"type":"ConnectionLimit","config":{"perSourceIp":{"maxConnections":max}}}]),
        Default::default(),
    )
}

#[tokio::test]
async fn source_slots_survive_reload_without_pinning_the_plugin_generation() {
    let filter = listener(18101);
    let a = "192.0.2.1:1".parse().unwrap();
    let mapped = "[::ffff:192.0.2.1]:2".parse().unwrap();
    let b = "192.0.2.2:1".parse().unwrap();
    let untracked = filter.accept_view(ConnectionView::Empty, Some(&a), 1).await.unwrap();
    assert!(filter.sources.get().is_none());
    let initial = limit_view(2);
    let ConnectionView::Ready(resource) = &initial else {
        panic!("missing policy")
    };
    let weak = Arc::downgrade(resource);
    let first = filter.accept_view(initial.clone(), Some(&a), 2).await.unwrap();
    let second = filter.accept_view(initial, Some(&mapped), 3).await.unwrap();
    assert!(weak.upgrade().is_none());
    assert!(filter.accept_view(limit_view(2), Some(&a), 4).await.is_none());
    let other = filter.accept_view(limit_view(2), Some(&b), 4).await.unwrap();
    let independent = listener(18102).accept_view(limit_view(1), Some(&a), 1).await.unwrap();
    drop(first);
    let reused = filter.accept_view(limit_view(2), Some(&a), 4).await.unwrap();
    assert!(filter.accept_view(limit_view(1), Some(&a), 5).await.is_none());
    let disabled = filter.accept_view(ConnectionView::Empty, Some(&a), 5).await.unwrap();
    assert!(filter.accept_view(limit_view(2), Some(&a), 6).await.is_none());
    let raised = filter.accept_view(limit_view(3), Some(&a), 6).await.unwrap();
    drop((second, reused, raised));
    let restored = filter.accept_view(limit_view(1), Some(&a), 4).await.unwrap();
    drop((restored, untracked, disabled, other, independent));
}

#[tokio::test]
async fn one_source_slot_per_chain_and_no_slot_on_later_denial_or_cancellation() {
    use crate::observe::metrics::global_metrics;
    use crate::runtime::server::downstream_connections::{admit_downstream_connection, ConnectionCounter};
    use futures::FutureExt;

    let filter = listener(18103);
    let peer = "192.0.2.3:1".parse().unwrap();
    let view = source_view(
        serde_json::json!([
            {"type":"ConnectionLimit","config":{"perSourceIp":{"maxConnections":1}}},
            {"type":"ConnectionLimit","config":{"maxConnections":1,"perSourceIp":{"maxConnections":1}}}
        ]),
        Default::default(),
    );
    assert!(filter.accept_view(view.clone(), None, 1).await.is_none());
    assert!(filter.accept_view(view.clone(), Some(&peer), 2).await.is_none());
    let global = Arc::new(ConnectionCounter::unlimited());
    let local = Arc::new(ConnectionCounter::unlimited());
    let pending = admit_downstream_connection(global_metrics(), false, &global, &local, |ordinal| {
        let admitted = filter.accept_view(view.clone(), Some(&peer), ordinal);
        async move {
            let admission = admitted.await.unwrap();
            std::future::pending::<()>().await;
            Some(admission)
        }
    });
    let mut pending = Box::pin(pending);
    assert!(pending.as_mut().now_or_never().is_none());
    assert!(filter.accept_view(limit_view(1), Some(&peer), 2).await.is_none());
    assert_eq!((global.active(), local.active()), (1, 1));
    drop(pending);
    assert_eq!((global.active(), local.active()), (0, 0));
    let permit = admit_downstream_connection(global_metrics(), false, &global, &local, |ordinal| {
        filter.accept_view(view.clone(), Some(&peer), ordinal)
    })
    .await
    .unwrap();
    let permit = pingora_core::listeners::ConnectionPermit::new(permit);
    assert!(filter.accept_view(limit_view(1), Some(&peer), 2).await.is_none());
    drop(permit);
    assert!(filter.accept_view(view, Some(&peer), 1).await.is_some());
    assert_eq!((global.active(), local.active()), (0, 0));
}

#[tokio::test]
async fn source_tracking_follows_executable_policy_and_rejects_route_before_consumption() {
    use edgion_resources::resources::plugin_policy::{PluginPolicyEntryConfig, PolicyActionKind};
    let filter = listener(18104);
    let peer = "192.0.2.4:1".parse().unwrap();
    let entries = serde_json::json!([{"type":"ConnectionLimit","config":{"perSourceIp":{"maxConnections":1}}}]);
    for (action, accepted) in [(PolicyActionKind::Bypass, true), (PolicyActionKind::Block, false)] {
        let mut policy = PluginPolicyConfig::default();
        policy.deny.push(PluginPolicyEntryConfig {
            name: "stream/ConnectionLimit".into(),
            action: Some(action),
            block_status: None,
        });
        assert_eq!(
            filter
                .accept_view(source_view(entries.clone(), policy), Some(&peer), 1)
                .await
                .is_some(),
            accepted
        );
    }
    let mut disabled = entries.clone();
    disabled[0]["enable"] = false.into();
    assert!(filter
        .accept_view(source_view(disabled, Default::default()), Some(&peer), 1)
        .await
        .is_some());
    assert!(filter.accept_view(limit_view(0), Some(&peer), 1).await.is_none());
    assert!(filter.sources.get().is_none());

    let view = source_view(
        serde_json::json!([
            {"type":"ConnectionRateLimit","config":{"perListener":{"rate":1,"interval":"1h"}}},
            entries[0].clone()
        ]),
        Default::default(),
    );
    let ConnectionView::Ready(resource) = &view else {
        panic!("missing policy")
    };
    // Both TCPRoute and UDPRoute use this layer. RemoteIp exists on TCP only.
    for remote in [None, Some(peer.ip())] {
        let mut route = StreamContext::new(peer.ip(), 18104, StreamLayer::Tcp, 1);
        route.remote_ip = remote;
        assert!(matches!(
            resource.stream_plugin_runtime.run(&route).await,
            StreamPluginResult::Deny(_)
        ));
    }
    assert!(filter.accept_view(view, Some(&peer), 1).await.is_some());
}

#[test]
fn concurrent_admissions_cannot_exceed_either_limit() {
    use crate::observe::metrics::global_metrics;
    use crate::runtime::server::downstream_connections::{admit_downstream_connection, ConnectionCounter};
    let view = source_view(
        serde_json::json!([{
            "type":"ConnectionLimit","config":{"maxConnections":5,"perSourceIp":{"maxConnections":2}}
        }]),
        Default::default(),
    );
    let filter = listener(18105);
    let global = Arc::new(ConnectionCounter::unlimited());
    let local = Arc::new(ConnectionCounter::unlimited());
    // Start with one retained slot. With two independent ordinals, racing
    // attempts can transiently count each other and leave capacity unused.
    let first = SocketAddr::from(([192, 0, 2, 0], 1000));
    let existing = futures::executor::block_on(admit_downstream_connection(
        global_metrics(),
        false,
        &global,
        &local,
        |ordinal| filter.accept_view(view.clone(), Some(&first), ordinal),
    ))
    .unwrap();
    let start = std::sync::Barrier::new(24);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..24)
            .map(|i| {
                let peer = SocketAddr::from(([192, 0, 2, i % 4], 1000));
                let (start, global, local, filter, view) = (&start, &global, &local, &filter, view.clone());
                scope.spawn(move || {
                    start.wait();
                    let permit = futures::executor::block_on(admit_downstream_connection(
                        global_metrics(),
                        false,
                        global,
                        local,
                        |ordinal| filter.accept_view(view, Some(&peer), ordinal),
                    ));
                    (i % 4, permit)
                })
            })
            .collect();
        let held: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let mut counts = [1, 0, 0, 0];
        for (index, permit) in &held {
            counts[*index as usize] += usize::from(permit.is_some());
        }
        assert!(counts.iter().all(|n| *n <= 2));
        assert!((1..=5).contains(&counts.iter().sum::<usize>()));
        assert_eq!(local.active(), counts.iter().sum::<usize>() as u64);
    });
    drop(existing);
    assert_eq!((local.active(), global.active()), (0, 0));
}

#[test]
fn concurrent_single_source_admits_exactly_two_until_their_permits_drop() {
    let view = limit_view(2);
    let filter = listener(18106);
    let start = std::sync::Barrier::new(16);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (1..=16)
            .map(|port| {
                let peer = SocketAddr::from(([192, 0, 2, 1], port));
                let (start, filter, view) = (&start, &filter, view.clone());
                scope.spawn(move || {
                    start.wait();
                    futures::executor::block_on(filter.accept_view(view, Some(&peer), 1))
                })
            })
            .collect();
        let held: Vec<_> = handles.into_iter().filter_map(|h| h.join().unwrap()).collect();
        assert_eq!(held.len(), 2);
    });
    let peer = "192.0.2.1:17".parse().unwrap();
    assert!(futures::executor::block_on(filter.accept_view(limit_view(1), Some(&peer), 1)).is_some());
}
