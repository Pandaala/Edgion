use std::collections::HashMap;

use super::*;
use edgion_resources::constants::annotations::edgion::EDGION_STREAM_PLUGINS;
use edgion_resources::resources::gateway::GatewaySpec;
use edgion_resources::resources::proxy_protocol::ProxyProtocolPolicySourceKind;

impl ProxyProtocolPolicyRuntime {
    pub(crate) fn preflight_and_freeze<'a>(
        &self,
        gateways: impl IntoIterator<Item = &'a Gateway>,
    ) -> Result<PreparedProxyProtocolPolicies> {
        let startup = self.prepare_startup(gateways)?;
        let prepared = startup.prepared.clone();
        self.finish_publication();
        let retained = startup
            .snapshot
            .iter()
            .filter(|(key, _)| prepared.get(key).is_some())
            .map(|(key, policy)| {
                let owner = policy.contributors.first().unwrap();
                (key.clone(), RetainedBind::new(owner.gateway_key.clone(), owner.addr))
            })
            .collect();
        self.freeze_selected(startup, retained)?;
        Ok(prepared)
    }
}

fn gateway(name: &str, port: i32, state: ResolvedInboundProxyProtocol) -> Gateway {
    let mut gateway = Gateway::new(
        name,
        GatewaySpec {
            shared_listener_admission_pending: false,
            current_status: None,
            gateway_class_name: "edgion".to_string(),
            listeners: Some(vec![Listener {
                name: "tcp".to_string(),
                hostname: None,
                port,
                protocol: "TCP".to_string(),
                tls: None,
                allowed_routes: None,
            }]),
            addresses: None,
            tls: None,
            allowed_listeners: None,
            infrastructure: None,
            default_scope: None,
            resolved_inbound_proxy_protocol: state,
        },
    );
    gateway.metadata.namespace = Some("default".to_string());
    gateway
}

fn ready(policy: CanonicalProxyProtocolTrustPolicy) -> ResolvedInboundProxyProtocol {
    ResolvedInboundProxyProtocol::Ready {
        listener_names: vec!["tcp".to_string()],
        policy,
        source: ProxyProtocolPolicySourceKind::Inline,
    }
}

fn retained_gateway(gateway: &Gateway, addr: &str) -> (ListenerKey, RetainedBind) {
    (
        key_for(gateway),
        RetainedBind::new(gateway.key_name(), addr.parse().unwrap()),
    )
}

/// Listener identity follows the local bind IP, not `spec.addresses`.
fn with_bind_ip(mut gateway: Gateway, ip: &str) -> Gateway {
    gateway
        .metadata
        .annotations
        .get_or_insert_with(Default::default)
        .insert(
            edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP.to_string(),
            ip.to_string(),
        );
    gateway
}

#[test]
fn preflight_mapping_and_trusted_matcher_are_exact() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let required = gateway("required", 18080, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    let trusted = gateway(
        "trusted",
        18081,
        ready(CanonicalProxyProtocolTrustPolicy::TrustedSources {
            trusted_cidrs: vec!["10.0.0.0/8".to_string()],
        }),
    );
    assert!(matches!(
        runtime.observe_snapshot([&required, &trusted]),
        SnapshotDisposition::Publish
    ));
    let prepared = runtime.preflight_and_freeze([&required, &trusted]).unwrap();

    let required_key = ListenerKey::new(resolve_listener_addr(&required, 18080), "TCP");
    assert!(matches!(
        prepared.get(&required_key).unwrap().current().as_ref(),
        PreparedProxyProtocolPolicy::Required
    ));
    let trusted_key = ListenerKey::new(resolve_listener_addr(&trusted, 18081), "TCP");
    let policy = prepared.get(&trusted_key).unwrap().current();
    let PreparedProxyProtocolPolicy::TrustedSources { trust, cidr_count } = policy.as_ref() else {
        panic!("trustedSources must prepare a matcher")
    };
    assert_eq!(*cidr_count, 1);
    assert!(trust.is_trusted(&"10.2.3.4:1".parse().unwrap()));
    assert!(!trust.is_trusted(&"192.0.2.1:1".parse().unwrap()));
}

#[test]
fn shared_listener_requires_identical_declarations() {
    let required = gateway("a", 18082, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    let disabled = gateway("b", 18082, ResolvedInboundProxyProtocol::Disabled);
    let key = ListenerKey::new(resolve_listener_addr(&required, 18082), "TCP");
    let snapshot = aggregate_snapshot(
        [&required, &disabled, &required],
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        None,
    )
    .unwrap();
    assert_eq!(
        snapshot[&key].declaration,
        ProxyProtocolPolicyDeclaration::Blocked("SharedListenerPolicyConflict")
    );
    let invalid = gateway("c", 18082, invalid_ref());
    assert_eq!(
        aggregate_snapshot(
            [&required, &disabled, &invalid],
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            None
        )
        .unwrap(),
        aggregate_snapshot(
            [&invalid, &disabled, &required],
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            None
        )
        .unwrap()
    );
}

#[test]
fn bound_listener_publishes_all_mode_transitions_once_per_handshake() {
    use ProxyProtocolAction::{Optional, Required, Skip};

    let runtime = ProxyProtocolPolicyRuntime::new();
    let disabled = gateway("a", 18083, ResolvedInboundProxyProtocol::Disabled);
    let required = gateway("a", 18083, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    let trusted = |cidr: &str| {
        gateway(
            "a",
            18083,
            ready(CanonicalProxyProtocolTrustPolicy::TrustedSources {
                trusted_cidrs: vec![cidr.to_owned()],
            }),
        )
    };
    let trusted_a = trusted("10.0.0.0/8");
    let trusted_b = trusted("192.0.2.0/24");
    let peer = "10.1.1.1:4321".parse().unwrap();
    runtime.observe_snapshot([&disabled]);
    let prepared = runtime.preflight_and_freeze([&disabled]).unwrap();
    let key = key_for(&disabled);
    let handle = prepared.get(&key).unwrap();
    let gate = runtime.listener_blocked(&key);
    assert!(runtime.can_wipe_gateways());
    let mut old_action = Skip;
    for (gateway, action) in [
        (&required, Required),
        (&trusted_a, Optional),
        (&trusted_b, Skip),
        (&trusted_a, Optional),
        (&disabled, Skip),
        (&trusted_a, Optional),
        (&required, Required),
        (&disabled, Skip),
    ] {
        assert!(matches!(
            runtime.observe_snapshot([gateway]),
            SnapshotDisposition::Publish
        ));
        let decision_before_commit = handle.action(Some(&peer)).unwrap();
        assert_eq!(decision_before_commit, old_action);
        assert!(!gate.load(Ordering::Acquire));
        assert!(!runtime.can_wipe_gateways());
        runtime.finish_publication();
        assert_eq!(handle.action(Some(&peer)).unwrap(), action);
        assert_eq!(runtime.can_wipe_gateways(), std::ptr::eq(gateway, &disabled));
        old_action = action;
    }
}

#[test]
fn redundant_same_policy_contributor_add_remove_and_reorder_do_not_trip() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let first = gateway("a", 18084, ResolvedInboundProxyProtocol::Disabled);
    let second = gateway("b", 18084, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot([&first]);
    runtime.preflight_and_freeze([&first]).unwrap();
    assert!(matches!(
        runtime.observe_snapshot([&first, &second]),
        SnapshotDisposition::Publish
    ));
    assert!(matches!(
        runtime.observe_snapshot([&second, &first]),
        SnapshotDisposition::Publish
    ));
    assert!(matches!(
        runtime.observe_snapshot([&first]),
        SnapshotDisposition::Publish
    ));
    assert!(!runtime.is_fatal());
}

#[test]
fn enabled_socket_topology_changes_trip_the_guard() {
    let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("127.0.0.1".parse().unwrap()));
    let initial = with_bind_ip(
        gateway("a", 18103, ready(CanonicalProxyProtocolTrustPolicy::Required {})),
        "0.0.0.0",
    );
    let changed = gateway("a", 18103, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    assert_eq!(key_for(&initial), key_for(&changed));
    runtime.observe_snapshot([&initial]);
    runtime.preflight_and_freeze([&initial]).unwrap();
    assert!(matches!(
        runtime.observe_snapshot([&changed]),
        SnapshotDisposition::RejectFatal
    ));

    let runtime = ProxyProtocolPolicyRuntime::new();
    let initial = gateway("remove", 18104, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot([&initial]);
    runtime.preflight_and_freeze([&initial]).unwrap();
    let enabled = gateway("remove", 18104, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    runtime.observe_snapshot([&enabled]);
    runtime.finish_publication();
    assert!(matches!(
        runtime.observe_snapshot(std::iter::empty()),
        SnapshotDisposition::RejectFatal
    ));
}

#[test]
fn disabled_listener_add_remove_and_readd_do_not_trip() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let initial = gateway("remove", 18130, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot([&initial]);
    runtime.preflight_and_freeze([&initial]).unwrap();
    assert!(matches!(
        runtime.observe_snapshot(std::iter::empty()),
        SnapshotDisposition::Publish
    ));
    assert!(!runtime.is_fatal());
    assert!(matches!(
        runtime.observe_snapshot([&initial]),
        SnapshotDisposition::Publish
    ));
    let extra = gateway("extra", 18131, ResolvedInboundProxyProtocol::Disabled);
    assert!(matches!(
        runtime.observe_snapshot([&initial, &extra]),
        SnapshotDisposition::Publish
    ));
    assert!(!runtime.is_fatal());
}

#[test]
fn listener_identity_change_with_same_socket_declaration_does_not_trip() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let initial = gateway("a", 18105, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    runtime.observe_snapshot([&initial]);
    runtime.preflight_and_freeze([&initial]).unwrap();

    let mut changed = initial.clone();
    changed.spec.listeners.as_mut().unwrap()[0].name = "renamed".to_string();
    if let ResolvedInboundProxyProtocol::Ready { listener_names, .. } =
        &mut changed.spec.resolved_inbound_proxy_protocol
    {
        *listener_names = vec!["renamed".to_string()];
    }
    assert!(matches!(
        runtime.observe_snapshot([&changed]),
        SnapshotDisposition::Publish
    ));
    assert!(!runtime.is_fatal());
}

#[test]
fn impossible_ready_and_invalid_transport_policy_abort_startup() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let mut udp = gateway("udp", 18106, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    udp.spec.listeners.as_mut().unwrap()[0].protocol = "UDP".to_string();
    runtime.observe_snapshot([&udp]);
    assert!(runtime
        .preflight_and_freeze([&udp])
        .unwrap_err()
        .to_string()
        .contains("ImpossibleReadyState"));

    let invalid_sets = vec![
        vec![],
        vec!["0.0.0.0/0".to_string()],
        vec!["not-a-cidr".to_string()],
        vec!["x".repeat(65)],
        vec!["10.0.0.0/8".to_string(), "10.0.0.0/8".to_string()],
        vec!["192.0.2.0/24".to_string(), "10.0.0.0/8".to_string()],
        vec!["10.1.2.3/8".to_string()],
        vec!["192.0.2.1".to_string()],
    ];
    for (index, trusted_cidrs) in invalid_sets.into_iter().enumerate() {
        let runtime = ProxyProtocolPolicyRuntime::new();
        let invalid = gateway(
            &format!("invalid-{index}"),
            18107 + index as i32,
            ready(CanonicalProxyProtocolTrustPolicy::TrustedSources { trusted_cidrs }),
        );
        assert!(matches!(
            runtime.observe_snapshot([&invalid]),
            SnapshotDisposition::Publish
        ));
        assert!(runtime
            .preflight_and_freeze([&invalid])
            .unwrap_err()
            .to_string()
            .contains("InvalidTransportPolicy"));
    }

    let runtime = ProxyProtocolPolicyRuntime::new();
    let over_limit = gateway(
        "over-limit",
        18120,
        ready(CanonicalProxyProtocolTrustPolicy::TrustedSources {
            trusted_cidrs: (0..=256)
                .map(|index| format!("10.{}.{}.1/32", index / 256, index % 256))
                .collect(),
        }),
    );
    runtime.observe_snapshot([&over_limit]);
    assert!(runtime
        .preflight_and_freeze([&over_limit])
        .unwrap_err()
        .to_string()
        .contains("InvalidTransportPolicy"));
}

#[tokio::test]
async fn fatal_guard_runs_before_connection_accounting_and_stream_filter() {
    use crate::plugins::stream::StreamPluginConnectionFilter;
    use crate::runtime::server::downstream_connections::{ConnectionCounter, ListenerAdmissionFilter};
    use pingora_core::listeners::ConnectionAdmission;

    let runtime = Arc::new(ProxyProtocolPolicyRuntime::new());
    let disabled = gateway("a", 18085, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot([&disabled]);
    runtime.preflight_and_freeze([&disabled]).unwrap();
    let required = gateway("new", 18086, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    runtime.observe_snapshot([&required]);
    assert!(runtime.is_fatal());

    let global = Arc::new(ConnectionCounter::unlimited());
    let listener = Arc::new(ConnectionCounter::unlimited());
    let filter = ListenerAdmissionFilter::new(
        runtime,
        Arc::clone(&global),
        Arc::clone(&listener),
        StreamPluginConnectionFilter::new(ListenerKey::new("0.0.0.0:18085".parse().unwrap(), "TCP"), 18085),
    );
    // An accepting chain isolates the guard: a tripped policy must reject
    // without counting the socket or running the chain.
    let ran = std::sync::atomic::AtomicBool::new(false);
    let admission = filter
        .admit_with(|_| {
            ran.store(true, std::sync::atomic::Ordering::Relaxed);
            async { Some(Default::default()) }
        })
        .await;
    assert!(matches!(admission, ConnectionAdmission::Reject));
    assert!(!ran.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(global.active(), 0);
    assert_eq!(listener.active(), 0);
}

#[test]
fn full_relist_identity_is_order_independent() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let first = gateway("a", 18086, ResolvedInboundProxyProtocol::Disabled);
    let second = gateway("b", 18087, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot([&first, &second]);
    runtime.preflight_and_freeze([&first, &second]).unwrap();
    assert!(matches!(
        runtime.observe_snapshot([&second, &first]),
        SnapshotDisposition::Publish
    ));
}

fn invalid_ref() -> ResolvedInboundProxyProtocol {
    ResolvedInboundProxyProtocol::Invalid {
        code: ProxyProtocolConfigErrorCode::ReferenceNotFound,
        listener_names: vec!["tcp".to_string()],
        reference: None,
    }
}

#[test]
fn startup_race_allows_equivalent_disabled_but_never_stale_quarantine() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let disabled = gateway("a", 18147, ResolvedInboundProxyProtocol::Disabled);
    let invalid = gateway("a", 18147, invalid_ref());
    runtime.observe_snapshot([&disabled]);
    assert!(runtime.preflight_and_freeze(std::iter::empty()).is_ok());
    for stale in [vec![&disabled], vec![]] {
        let runtime = ProxyProtocolPolicyRuntime::new();
        runtime.observe_snapshot([&invalid]);
        let error = runtime.preflight_and_freeze(stale).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Gateway policy snapshot changed while startup preflight was being prepared"
        );
    }
}

#[test]
fn invalid_listener_is_skipped_at_startup_and_needs_restart_after_repair() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let invalid = gateway("bad", 18088, invalid_ref());
    let healthy = gateway("ok", 18089, ResolvedInboundProxyProtocol::Disabled);
    let repaired = gateway("bad", 18088, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    let bad = ListenerKey::new(resolve_listener_addr(&invalid, 18088), "TCP");
    let ok = ListenerKey::new(resolve_listener_addr(&healthy, 18089), "TCP");
    runtime.observe_snapshot([&invalid, &healthy]);
    assert!(
        runtime.preflight_and_freeze([&repaired, &healthy]).is_err(),
        "stale startup copy"
    );
    let prepared = runtime.preflight_and_freeze([&invalid, &healthy]).unwrap();
    assert!(prepared.is_blocked(&bad));
    assert!(prepared.get(&bad).is_none());
    assert!(matches!(
        prepared.get(&ok).unwrap().current().as_ref(),
        PreparedProxyProtocolPolicy::Disabled
    ));
    assert!(matches!(
        runtime.observe_snapshot([&repaired, &healthy]),
        SnapshotDisposition::Publish
    ));
    runtime.finish_publication();
    assert!(runtime.listener_blocked(&bad).load(Ordering::Acquire));
    assert!(!runtime.listener_blocked(&ok).load(Ordering::Acquire));
}

#[tokio::test]
async fn bound_listener_reopens_only_after_matching_repair_is_published() {
    use crate::plugins::stream::StreamPluginConnectionFilter;
    use crate::runtime::server::downstream_connections::{ConnectionCounter, ListenerAdmissionFilter};
    use pingora_core::listeners::ConnectionAdmission;

    let runtime = Arc::new(ProxyProtocolPolicyRuntime::new());
    let initial = gateway("a", 18140, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    let invalid = gateway("a", 18140, invalid_ref());
    let healthy = gateway("b", 18141, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot([&initial, &healthy]);
    runtime.preflight_and_freeze([&initial, &healthy]).unwrap();
    assert!(matches!(
        runtime.observe_snapshot([&invalid, &healthy]),
        SnapshotDisposition::Publish
    ));
    let key = ListenerKey::new(resolve_listener_addr(&initial, 18140), "TCP");
    let ok = ListenerKey::new(resolve_listener_addr(&healthy, 18141), "TCP");
    let make_filter = |key, port| {
        ListenerAdmissionFilter::for_listener(
            runtime.clone(),
            Arc::new(ConnectionCounter::unlimited()),
            StreamPluginConnectionFilter::new(key, port),
        )
    };
    let bad_filter = make_filter(key.clone(), 18140);
    let healthy_filter = make_filter(ok, 18141);
    let reject_chain = |_| async { panic!("blocked listener reached stream plugins") };
    assert!(matches!(
        bad_filter.admit_with(reject_chain).await,
        ConnectionAdmission::Reject
    ));
    assert!(matches!(
        healthy_filter.admit_with(|_| async { Some(Default::default()) }).await,
        ConnectionAdmission::Accept(_)
    ));
    runtime.finish_publication();
    runtime.observe_snapshot([&healthy, &initial]);
    // Even a service constructed during the recovery publication must see the closed gate.
    assert!(matches!(
        make_filter(key, 18140).admit_with(reject_chain).await,
        ConnectionAdmission::Reject
    ));
    runtime.finish_publication();
    assert!(matches!(
        bad_filter.admit_with(|_| async { Some(Default::default()) }).await,
        ConnectionAdmission::Accept(_)
    ));
}

#[test]
fn isolated_listener_does_not_mask_a_valid_transition_elsewhere() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let a = gateway("a", 18142, ResolvedInboundProxyProtocol::Disabled);
    let b = gateway("b", 18143, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot([&a, &b]);
    runtime.preflight_and_freeze([&a, &b]).unwrap();
    let invalid = gateway("a", 18142, invalid_ref());
    let changed = gateway("b", 18148, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    assert!(matches!(
        runtime.observe_snapshot([&invalid, &changed]),
        SnapshotDisposition::RejectFatal
    ));
    assert_eq!(
        runtime.fatal_diagnostic().unwrap().gateway_key.as_deref(),
        Some("default/b")
    );
}

#[test]
fn invalid_selection_only_narrows_isolation_when_its_scope_is_known() {
    use ProxyProtocolConfigErrorCode::*;
    for (code, names, block_other) in [
        (ReferenceNotFound, vec!["tcp"], false),
        (SharedListenerConflict, vec!["tcp"], true),
        (InvalidListenerSelection, vec!["tcp"], true),
        (ReferenceDisabled, vec![], true),
        (ReferenceDisabled, vec!["typo"], true),
        (ReferenceDisabled, vec!["tcp", "tcp"], true),
        (ReferenceDisabled, vec!["udp"], true),
    ] {
        let mut g = gateway(
            "multi",
            18144,
            ResolvedInboundProxyProtocol::Invalid {
                code,
                listener_names: names.into_iter().map(str::to_owned).collect(),
                reference: None,
            },
        );
        let listeners = g.spec.listeners.as_mut().unwrap();
        let first = listeners[0].clone();
        listeners.push(Listener {
            name: "other".into(),
            port: 18145,
            ..first.clone()
        });
        listeners.push(Listener {
            name: "udp".into(),
            protocol: "UDP".into(),
            port: 18146,
            ..first
        });
        let snapshot = aggregate_snapshot([&g], IpAddr::V4(Ipv4Addr::UNSPECIFIED), None).unwrap();
        assert!(blocked(
            &snapshot,
            &ListenerKey::new(resolve_listener_addr(&g, 18144), "TCP")
        ));
        assert_eq!(
            blocked(&snapshot, &ListenerKey::new(resolve_listener_addr(&g, 18145), "TCP")),
            block_other
        );
        assert!(!snapshot.contains_key(&ListenerKey::new(resolve_listener_addr(&g, 18146), "UDP")));
    }
}

#[test]
fn prospective_snapshot_helper_has_stable_gateway_keys() {
    let gateway = gateway("stable", 18089, ResolvedInboundProxyProtocol::Disabled);
    let map = HashMap::from([(gateway.key_name(), Arc::new(gateway))]);
    let snapshot = aggregate_snapshot(map.values().map(Arc::as_ref), IpAddr::V4(Ipv4Addr::UNSPECIFIED), None).unwrap();
    assert_eq!(snapshot.len(), 1);
}

fn with_protocol(mut gateway: Gateway, protocol: &str) -> Gateway {
    gateway.spec.listeners.as_mut().unwrap()[0].protocol = protocol.to_string();
    gateway
}

fn key_for(gateway: &Gateway) -> ListenerKey {
    let listener = &gateway.spec.listeners.as_ref().unwrap()[0];
    ListenerKey::new(resolve_listener_addr(gateway, listener.port), &listener.protocol)
}

#[test]
fn stream_plugin_warning_tracks_published_transitions_on_bound_listeners() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(log.as_file().try_clone().unwrap())
        .finish();
    let count = || {
        std::fs::read_to_string(log.path())
            .unwrap()
            .matches("edgion-stream-plugins runs before the PROXY header")
            .count()
    };
    tracing::subscriber::with_default(subscriber, || {
        let runtime = ProxyProtocolPolicyRuntime::new();
        let required = crate::test_current_status::processed(gateway(
            "active",
            18158,
            ready(CanonicalProxyProtocolTrustPolicy::Required {}),
        ));
        let mut combined = required.clone();
        combined
            .metadata
            .annotations
            .get_or_insert_with(Default::default)
            .insert(EDGION_STREAM_PLUGINS.into(), "policy".into());
        let mut blank = required.clone();
        blank
            .metadata
            .annotations
            .get_or_insert_with(Default::default)
            .insert(EDGION_STREAM_PLUGINS.into(), "  \t ".into());
        let mut disabled = combined.clone();
        disabled.spec.resolved_inbound_proxy_protocol = ResolvedInboundProxyProtocol::Disabled;
        let mut trusted = combined.clone();
        trusted.spec.resolved_inbound_proxy_protocol = ready(CanonicalProxyProtocolTrustPolicy::TrustedSources {
            trusted_cidrs: vec!["192.0.2.0/24".into()],
        });
        let mut invalid = combined.clone();
        invalid.spec.resolved_inbound_proxy_protocol = invalid_ref();
        let mut ineligible = combined.clone();
        ineligible.spec.current_status = None;

        runtime.observe_snapshot([&combined]);
        runtime.preflight_and_freeze([&combined]).unwrap();
        assert_eq!(count(), 1);
        let mut skipped = combined.clone();
        skipped.metadata.name = Some("skipped".into());
        skipped.spec.listeners.as_mut().unwrap()[0].port += 1;
        // No callback is installed for an isolated startup key.
        let mut skipped_invalid = skipped.clone();
        skipped_invalid.spec.resolved_inbound_proxy_protocol = invalid_ref();
        let other_runtime = ProxyProtocolPolicyRuntime::new();
        other_runtime.observe_snapshot([&skipped_invalid]);
        other_runtime.preflight_and_freeze([&skipped_invalid]).unwrap();
        other_runtime.observe_snapshot([&skipped]);
        other_runtime.finish_publication();
        assert_eq!(count(), 1);

        for (next, expected) in [
            (&combined, 1),
            (&trusted, 1),
            (&disabled, 1),
            (&required, 1),
            (&blank, 1),
            (&combined, 2),
            (&combined, 2),
            (&invalid, 2),
            (&combined, 3),
            (&disabled, 3),
            (&combined, 4),
            (&ineligible, 4),
            (&combined, 5),
        ] {
            let previous = count();
            assert!(matches!(runtime.observe_snapshot([next]), SnapshotDisposition::Publish));
            assert_eq!(count(), previous);
            runtime.finish_publication();
            assert_eq!(count(), expected);
        }
    });
}

#[test]
fn startup_isolates_only_directly_overlapping_tcp_endpoints() {
    let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("127.0.0.1".parse().unwrap()));
    let invalid = gateway("bad-default", 18150, invalid_ref());
    let disabled = |name| gateway(name, 18150, ResolvedInboundProxyProtocol::Disabled);
    let wildcard = with_protocol(with_bind_ip(disabled("wildcard"), "::"), "HTTP");
    let mapped = with_protocol(with_bind_ip(disabled("mapped"), "::ffff:127.0.0.1"), "HTTPS");
    let separate = with_bind_ip(disabled("separate"), "127.0.0.2");
    let udp = with_protocol(disabled("udp"), "UDP");
    let gateways = [&invalid, &wildcard, &mapped, &separate, &udp];
    runtime.observe_snapshot(gateways);
    let prepared = runtime.preflight_and_freeze(gateways).unwrap();
    for g in [&invalid, &wildcard, &mapped] {
        assert!(prepared.is_blocked(&key_for(g)));
    }
    assert!(matches!(
        prepared.get(&key_for(&separate)).unwrap().current().as_ref(),
        PreparedProxyProtocolPolicy::Disabled
    ));
    assert!(!prepared.is_blocked(&key_for(&udp)));
}

#[test]
fn stale_same_key_bind_address_fails_preflight() {
    let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("127.0.0.2".parse().unwrap()));
    let original = gateway("a", 18151, ResolvedInboundProxyProtocol::Disabled);
    let wildcard = with_bind_ip(original.clone(), "0.0.0.0");
    assert_eq!(key_for(&original), key_for(&wildcard));
    runtime.observe_snapshot([&wildcard]);
    assert!(runtime.preflight_and_freeze([&original]).is_err());
    runtime.preflight_and_freeze([&wildcard]).unwrap();
}

// Only the serving Gateway reaches listener construction. The policy runtime
// receives both declarations in each full snapshot.
fn bind_exchange(wildcard_serves: bool, state: ResolvedInboundProxyProtocol) -> [Gateway; 2] {
    let mut serving = with_protocol(gateway("serving", 18158, state.clone()), "HTTP");
    let mut skipped = with_protocol(gateway("skipped", 18158, state), "HTTP");
    serving.spec.listeners.as_mut().unwrap()[0].hostname = Some("serving.example.com".into());
    skipped.spec.listeners.as_mut().unwrap()[0].hostname = Some("skipped.example.com".into());
    skipped.spec.gateway_class_name = "missing".into();
    if wildcard_serves {
        serving = with_bind_ip(serving, "0.0.0.0");
    } else {
        skipped = with_bind_ip(skipped, "0.0.0.0");
    }
    assert_eq!(key_for(&serving), key_for(&skipped));
    [serving, skipped]
}

#[test]
fn full_snapshot_bind_exchange_rejects_policy_replacement_even_after_isolation() {
    for isolate_before_exchange in [false, true] {
        let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("::1".parse().unwrap()));
        let initial = bind_exchange(true, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
        runtime.observe_snapshot(&initial);
        runtime.finish_publication();
        let startup = runtime.prepare_startup(&initial).unwrap();
        let (key, bound) = retained_gateway(&initial[0], "0.0.0.0:18158");
        let handle = Arc::clone(startup.prepared.get(&key).unwrap());
        runtime
            .freeze_selected(startup, BTreeMap::from([(key.clone(), bound)]))
            .unwrap();

        if isolate_before_exchange {
            let blocked = bind_exchange(false, invalid_ref());
            assert!(matches!(
                runtime.observe_snapshot(&blocked),
                SnapshotDisposition::Publish
            ));
            runtime.finish_publication();
            assert!(runtime.listener_blocked(&key).load(Ordering::Acquire));
        }

        let swapped = bind_exchange(
            false,
            ready(CanonicalProxyProtocolTrustPolicy::TrustedSources {
                trusted_cidrs: vec!["192.0.2.0/24".into()],
            }),
        );
        assert!(matches!(
            runtime.observe_snapshot(&swapped),
            SnapshotDisposition::RejectFatal
        ));
        let diagnostic = runtime.fatal_diagnostic().unwrap();
        assert_eq!(diagnostic.code, "ListenerPolicyTransition");
        assert_eq!(diagnostic.listener_key, Some(key));
        assert_eq!(handle.action(None).unwrap(), ProxyProtocolAction::Required);
    }
}

#[test]
fn full_snapshot_bind_exchange_before_freeze_rejects_the_selected_wildcard() {
    let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("::1".parse().unwrap()));
    let required = ready(CanonicalProxyProtocolTrustPolicy::Required {});
    let initial = bind_exchange(true, required.clone());
    runtime.observe_snapshot(&initial);
    runtime.finish_publication();
    let stale = runtime.prepare_startup(&initial).unwrap();
    let swapped = bind_exchange(false, required);
    assert!(matches!(
        runtime.observe_snapshot(&swapped),
        SnapshotDisposition::Publish
    ));
    runtime.finish_publication();
    let error = runtime
        .freeze_selected(stale, BTreeMap::from([retained_gateway(&initial[0], "0.0.0.0:18158")]))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Gateway policy snapshot changed while startup preflight was being prepared"
    );

    let fresh = runtime.prepare_startup(&swapped).unwrap();
    runtime
        .freeze_selected(fresh, BTreeMap::from([retained_gateway(&swapped[0], "[::1]:18158")]))
        .unwrap();
}

#[test]
fn disabled_bind_exchange_cannot_enable_the_old_socket_later() {
    let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("::1".parse().unwrap()));
    let initial = bind_exchange(true, ResolvedInboundProxyProtocol::Disabled);
    runtime.observe_snapshot(&initial);
    runtime.finish_publication();
    let startup = runtime.prepare_startup(&initial).unwrap();
    runtime
        .freeze_selected(
            startup,
            BTreeMap::from([retained_gateway(&initial[0], "0.0.0.0:18158")]),
        )
        .unwrap();
    let moved = bind_exchange(false, ResolvedInboundProxyProtocol::Disabled);
    assert!(matches!(runtime.observe_snapshot(&moved), SnapshotDisposition::Publish));
    runtime.finish_publication();
    let enabled = bind_exchange(false, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    assert!(matches!(
        runtime.observe_snapshot(&enabled),
        SnapshotDisposition::RejectFatal
    ));
    assert_eq!(runtime.fatal_diagnostic().unwrap().code, "ListenerPolicyTransition");
}

#[test]
fn primary_removal_requires_a_constructible_startup_co_owner_at_the_frozen_address() {
    for constructible in [true, false] {
        let runtime = ProxyProtocolPolicyRuntime::new();
        let primary = gateway("primary", 18159, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
        let mut survivor = gateway("survivor", 18159, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
        let (key, mut bound) = retained_gateway(&primary, "0.0.0.0:18159");
        if constructible {
            bound.co_owners.insert(survivor.key_name());
        } else {
            survivor.spec.gateway_class_name = "missing".into();
        }
        runtime.observe_snapshot([&primary, &survivor]);
        runtime.finish_publication();
        let startup = runtime.prepare_startup([&primary, &survivor]).unwrap();
        runtime
            .freeze_selected(startup, BTreeMap::from([(key, bound)]))
            .unwrap();
        let outcome = runtime.observe_snapshot([&survivor]);
        if constructible {
            assert!(matches!(outcome, SnapshotDisposition::Publish));
        } else {
            assert!(matches!(outcome, SnapshotDisposition::RejectFatal));
            assert_eq!(runtime.fatal_diagnostic().unwrap().code, "ListenerPolicyTransition");
        }
    }
}

#[test]
fn startup_co_owner_cannot_validate_a_missing_primary_at_freeze_or_mask_its_later_move() {
    let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("::1".parse().unwrap()));
    let required = ready(CanonicalProxyProtocolTrustPolicy::Required {});
    let moved = gateway("primary", 18160, required.clone());
    let primary = with_bind_ip(moved.clone(), "0.0.0.0");
    let co_owner = with_bind_ip(gateway("other", 18160, required), "0.0.0.0");
    let selected = || {
        let (key, mut bound) = retained_gateway(&primary, "0.0.0.0:18160");
        bound.co_owners.insert(co_owner.key_name());
        BTreeMap::from([(key, bound)])
    };
    let initial = [&primary, &co_owner];
    runtime.observe_snapshot(initial);
    let stale = runtime.prepare_startup(initial).unwrap();
    runtime.observe_snapshot([&co_owner]);
    let error = runtime.freeze_selected(stale, selected()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Gateway policy snapshot changed while startup preflight was being prepared"
    );

    runtime.observe_snapshot(initial);
    runtime.finish_publication();
    let startup = runtime.prepare_startup(initial).unwrap();
    runtime.freeze_selected(startup, selected()).unwrap();
    assert!(matches!(
        runtime.observe_snapshot([&moved, &co_owner]),
        SnapshotDisposition::RejectFatal
    ));
    assert_eq!(runtime.fatal_diagnostic().unwrap().code, "ListenerPolicyTransition");
}

#[test]
fn withdrawal_during_selection_cannot_freeze_a_removed_disabled_endpoint() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let selected = with_bind_ip(
        gateway("selected", 18152, ResolvedInboundProxyProtocol::Disabled),
        "127.0.0.1",
    );
    runtime.observe_snapshot([&selected]);
    let startup = runtime.prepare_startup([&selected]).unwrap();
    runtime.observe_snapshot([]);
    let retained = BTreeMap::from([retained_gateway(&selected, "127.0.0.1:18152")]);
    let error = runtime.freeze_selected(startup, retained).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Gateway policy snapshot changed while startup preflight was being prepared"
    );
    assert!(runtime.preflight_and_freeze([]).is_ok());
}

#[test]
fn runtime_withdrawal_blocks_frozen_endpoint_after_removal_or_same_key_move() {
    for moved in [false, true] {
        let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("127.0.0.2".parse().unwrap()));
        let original = with_bind_ip(
            gateway("bound", 18152, ready(CanonicalProxyProtocolTrustPolicy::Required {})),
            "0.0.0.0",
        );
        let new_bind = gateway("bound", 18152, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
        let invalid = with_protocol(with_bind_ip(gateway("bad", 18152, invalid_ref()), "127.0.0.1"), "HTTP");
        let good = with_bind_ip(
            gateway("unrelated", 18153, ResolvedInboundProxyProtocol::Disabled),
            "127.0.0.1",
        );
        runtime.observe_snapshot([&original, &good]);
        runtime.finish_publication();
        let startup = runtime.prepare_startup([&original, &good]).unwrap();
        runtime
            .freeze_selected(
                startup,
                BTreeMap::from([
                    retained_gateway(&original, "0.0.0.0:18152"),
                    retained_gateway(&good, "127.0.0.1:18153"),
                ]),
            )
            .unwrap();
        let bound_gate = runtime.listener_blocked(&key_for(&original));
        let good_gate = runtime.listener_blocked(&key_for(&good));
        let mut prospective = vec![&invalid, &good];
        if moved {
            prospective.push(&new_bind);
        }
        assert!(matches!(
            runtime.observe_snapshot(prospective),
            SnapshotDisposition::Publish
        ));
        assert!(bound_gate.load(Ordering::Acquire));
        assert!(!good_gate.load(Ordering::Acquire));
        runtime.finish_publication();
        assert!(bound_gate.load(Ordering::Acquire));
        runtime.observe_snapshot([&original, &good]);
        assert!(bound_gate.load(Ordering::Acquire));
        runtime.finish_publication();
        assert!(!bound_gate.load(Ordering::Acquire));
    }
}

#[test]
fn shared_key_does_not_turn_valid_contributors_into_wildcard_block_sources() {
    let runtime = ProxyProtocolPolicyRuntime::with_bind_ip(Some("127.0.0.1".parse().unwrap()));
    let invalid = gateway("bad", 18154, invalid_ref());
    let wildcard = with_bind_ip(
        gateway("valid", 18154, ResolvedInboundProxyProtocol::Disabled),
        "0.0.0.0",
    );
    let other = with_protocol(
        with_bind_ip(
            gateway("other", 18154, ResolvedInboundProxyProtocol::Disabled),
            "127.0.0.2",
        ),
        "HTTP",
    );
    let inputs = [&invalid, &wildcard, &other];
    assert_eq!(key_for(&invalid), key_for(&wildcard));
    runtime.observe_snapshot(inputs);
    let prepared = runtime.preflight_and_freeze(inputs).unwrap();
    assert!(prepared.is_blocked(&key_for(&invalid)));
    assert!(matches!(
        prepared.get(&key_for(&other)).unwrap().current().as_ref(),
        PreparedProxyProtocolPolicy::Disabled
    ));
}

#[test]
fn freezing_while_repair_is_publishing_keeps_listener_closed() {
    let runtime = ProxyProtocolPolicyRuntime::new();
    let required = gateway("repair", 18156, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    let invalid = gateway("repair", 18156, invalid_ref());
    runtime.observe_snapshot([&required]);
    runtime.finish_publication();
    let startup = runtime.prepare_startup([&required]).unwrap();
    runtime.observe_snapshot([&invalid]);
    runtime.finish_publication();
    runtime.observe_snapshot([&required]);
    let key = key_for(&required);
    runtime
        .freeze_selected(startup, BTreeMap::from([retained_gateway(&required, "0.0.0.0:18156")]))
        .unwrap();
    let gate = runtime.listener_blocked(&key);
    assert!(gate.load(Ordering::Acquire));
    runtime.finish_publication();
    assert!(!gate.load(Ordering::Acquire));
}

#[tokio::test]
async fn unpublished_repair_keeps_the_last_valid_parser_for_already_admitted_connections() {
    use crate::plugins::stream::StreamPluginConnectionFilter;
    use crate::runtime::server::downstream_connections::{ConnectionCounter, ListenerAdmissionFilter};
    use pingora_core::listeners::ConnectionAdmission;

    let runtime = Arc::new(ProxyProtocolPolicyRuntime::new());
    let required = gateway("repair", 18157, ready(CanonicalProxyProtocolTrustPolicy::Required {}));
    let disabled = gateway("repair", 18157, ResolvedInboundProxyProtocol::Disabled);
    let invalid = gateway("repair", 18157, invalid_ref());
    runtime.observe_snapshot([&required]);
    let prepared = runtime.preflight_and_freeze([&required]).unwrap();
    let key = key_for(&required);
    let handle = prepared.get(&key).unwrap();
    let gate = runtime.listener_blocked(&key);
    let filter = ListenerAdmissionFilter::for_listener(
        runtime.clone(),
        Arc::new(ConnectionCounter::unlimited()),
        StreamPluginConnectionFilter::new(key, 18157),
    );
    let admitted = filter.admit_with(|_| async { Some(Default::default()) }).await;
    assert!(matches!(admitted, ConnectionAdmission::Accept(Some(_))));
    runtime.observe_snapshot([&invalid]);
    runtime.finish_publication();
    assert!(gate.load(Ordering::Acquire));
    runtime.observe_snapshot([&disabled]);
    assert!(gate.load(Ordering::Acquire));
    assert_eq!(handle.action(None).unwrap(), ProxyProtocolAction::Required);
    runtime.finish_publication();
    assert!(!gate.load(Ordering::Acquire));
    assert_eq!(handle.action(None).unwrap(), ProxyProtocolAction::Skip);
    drop(admitted);
}
