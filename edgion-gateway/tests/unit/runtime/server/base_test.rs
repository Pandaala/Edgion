use super::*;

fn startup_context(gateway: &Gateway) -> listener_builder::ListenerContext {
    let listener = gateway.spec.listeners.as_ref().unwrap()[0].clone();
    listener_builder::ListenerContext {
        gateway_namespace: gateway.metadata.namespace.clone(),
        gateway_name: gateway.name_any(),
        gateway_key: gateway.key_name(),
        listener_key: ListenerKey::new(resolve_listener_addr(gateway, listener.port), &listener.protocol),
        listener,
        bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        access_logger: Arc::new(AccessLogger::new()),
        egc: crate::config::bind_gateway_config(None),
        server_conf: Arc::new(Default::default()),
        downstream_h2_policy: DownstreamH2Policy::try_from(&crate::cli::config::ServerConfig::default()).unwrap(),
        downstream_connections: Arc::new(
            crate::runtime::server::downstream_connections::ConnectionCounter::unlimited(),
        ),
        enable_http2: parse_enable_http2_annotation(gateway),
        gateway_annotations: gateway
            .metadata
            .annotations
            .clone()
            .unwrap_or_default()
            .into_iter()
            .collect(),
        proxy_protocol_policy: Default::default(),
        proxy_protocol_source: None,
    }
}

fn startup_gateway(name: &str, protocol: &str) -> Gateway {
    crate::test_current_status::from_value(serde_json::json!({
        "metadata": {"name": name, "namespace": "test"},
        "spec": {"gatewayClassName": "shared", "listeners": [{"name": "listener", "port": 8443, "protocol": protocol}]}
    }))
    .unwrap()
}

fn priority(gateway: &Gateway) -> Option<bool> {
    startup_listener_priority(gateway, &gateway.spec.listeners.as_ref().unwrap()[0])
}

#[test]
fn startup_rejects_unsupported_tls_modes_even_without_status() {
    for (protocol, mode, expected) in [
        ("TLS", None, None),
        ("TLS", Some("Terminate"), None),
        ("TLS", Some("Passthrough"), Some(true)),
        ("HTTPS", None, Some(true)),
        ("HTTPS", Some("Passthrough"), None),
    ] {
        let mut gateway = startup_gateway("edge", protocol);
        gateway.spec.current_status = None;
        gateway.spec.listeners.as_mut().unwrap()[0].tls =
            mode.map(|mode| serde_json::from_value(serde_json::json!({"mode": mode})).unwrap());
        assert_eq!(priority(&gateway), expected, "{protocol} {mode:?}");
    }
}

fn candidate(gateway: &Gateway, fallback: bool) -> StartupCandidate {
    let context = startup_context(gateway);
    StartupCandidate {
        fallback_addr: fallback.then(|| resolve_listener_addr(gateway, context.listener.port)),
        inherited: edgion_resources::listener_key::gateway_local_bind_ip(gateway)
            .unwrap()
            .is_none(),
        context,
    }
}

#[test]
fn startup_prefers_admitted_physical_policy_over_native_fallback_in_both_orders() {
    use edgion_resources::resources::gateway::HttpServiceDeclaration;
    for protocol in ["HTTP", "HTTPS"] {
        let mut pending = startup_gateway("pending", protocol);
        pending.spec.current_status = None;
        pending.metadata.annotations = Some(std::collections::BTreeMap::from([
            ("edgion.io/http-to-https-redirect".into(), "true".into()),
            ("edgion.io/enable-http2".into(), "true".into()),
        ]));
        let mut admitted = startup_gateway("admitted", protocol);
        admitted.metadata.annotations = Some(std::collections::BTreeMap::from([(
            "edgion.io/enable-http2".into(),
            "false".into(),
        )]));
        for gateways in [[&pending, &admitted], [&admitted, &pending]] {
            let contexts = gateways
                .into_iter()
                .map(|gateway| candidate(gateway, priority(gateway).unwrap()))
                .collect();
            let StartupSelection {
                contexts: selected,
                retained,
            } = select_startup_listener_contexts(contexts).unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(
                retained[&selected[0].listener_key].co_owners,
                [pending.key_name()].into()
            );
            assert_eq!(selected[0].gateway_name, "admitted");
            assert!(!selected[0].enable_http2);
            assert_eq!(
                HttpServiceDeclaration::from_annotation_lookup(protocol, |key| {
                    selected[0].gateway_annotations.get(key).map(String::as_str)
                }),
                HttpServiceDeclaration::from_gateway(&admitted, protocol)
            );
        }
        let selected = select_startup_listener_contexts(vec![candidate(&pending, true)])
            .unwrap()
            .contexts;
        assert_eq!(selected.len(), 1, "native fallback must retain a physical acceptor");
        assert_eq!(selected[0].gateway_name, "pending");
        let equal =
            select_startup_listener_contexts(vec![candidate(&admitted, false), candidate(&pending, false)]).unwrap();
        assert_eq!(
            equal.contexts[0].gateway_name, "admitted",
            "equal priority preserves source order"
        );
    }
}

#[test]
fn startup_only_reserves_recovery_sockets_on_free_transports() {
    let http = startup_gateway("web", "HTTP");
    let https = startup_gateway("pending", "HTTPS");
    let udp = startup_gateway("dns", "UDP");
    for pending_first in [true, false] {
        let mut candidates = vec![candidate(&https, true), candidate(&http, false)];
        if !pending_first {
            candidates.reverse();
        }
        candidates.push(candidate(&udp, false));
        let selected = select_startup_listener_contexts(candidates).unwrap();
        assert_eq!(selected.contexts.len(), 2);
        assert_eq!(selected.retained.len(), 1);
        assert_eq!(selected.contexts[0].listener.protocol, "HTTP");
        assert_eq!(selected.contexts[1].listener.protocol, "UDP");
    }
    let selected = select_startup_listener_contexts(vec![
        candidate(&startup_gateway("stream", "TCP"), false),
        candidate(&udp, false),
    ])
    .unwrap();
    assert_eq!(selected.contexts.len(), 2);
    assert_eq!(selected.retained.len(), 1);
    assert!(select_startup_listener_contexts(vec![candidate(&http, false), candidate(&https, false)]).is_err());
}

#[test]
fn native_fallback_reserves_missing_certificate_before_static_failure_in_either_order() {
    use serde_json::json;
    let mut https = startup_gateway("z-cert", "HTTPS");
    let mut http = startup_gateway("a-static", "HTTP");
    https.spec.listeners.as_mut().unwrap()[0].tls = Some(serde_json::from_value(json!({
        "mode":"Terminate", "certificateRefs":[{"name":"late"}],
        "resolvedCertificateRefs":[{"index":0,"source":{"name":"late","kind":"Secret","group":"","namespace":"test"},"error":"NotFound"}]
    })).unwrap());
    http.spec.listeners.as_mut().unwrap()[0].allowed_routes = Some(
        serde_json::from_value(json!({
            "kinds":[{"kind":"TLSRoute"}]
        }))
        .unwrap(),
    );
    for gateway in [&mut http, &mut https] {
        let conditions = &mut gateway
            .spec
            .current_status
            .as_mut()
            .unwrap()
            .listeners
            .as_mut()
            .unwrap()[0]
            .conditions;
        let mut unready = conditions[0].clone();
        unready.type_ = "Programmed".into();
        unready.status = "False".into();
        unready.reason = "InvalidListener".into();
        conditions.push(unready);
    }
    for gateways in [[&http, &https], [&https, &http]] {
        let candidates = gateways
            .into_iter()
            .map(|gateway| candidate(gateway, priority(gateway).unwrap()))
            .collect();
        let selected = select_startup_listener_contexts(candidates).unwrap();
        assert_eq!(selected.contexts.len(), 1);
        assert_eq!(selected.contexts[0].listener.protocol, "HTTPS");
        let other = startup_gateway("b-static", "TCP");
        let mut tied = vec![candidate(&http, true), candidate(&other, true)];
        if gateways[0].name_any() == "z-cert" {
            tied.reverse();
        }
        assert_eq!(
            select_startup_listener_contexts(tied).unwrap().contexts[0].gateway_name,
            "a-static"
        );
    }
}

#[test]
fn recovery_preserves_wildcard_and_inconsistent_address_errors() {
    let explicit = |name: &str, protocol: &str, ip: &str| {
        let mut ctx = startup_context(&startup_gateway(name, protocol));
        ctx.bind_ip = ip.parse().unwrap();
        ctx.listener_key = ListenerKey::new(ctx.socket_addr(), protocol);
        StartupCandidate {
            fallback_addr: None,
            inherited: false,
            context: ctx,
        }
    };
    let pending = startup_gateway("pending", "HTTPS");
    for reverse in [false, true] {
        let mut udp = vec![
            explicit("explicit", "UDP", "0.0.0.0"),
            candidate(&startup_gateway("inherited", "UDP"), false),
        ];
        if reverse {
            udp.reverse();
        }
        assert!(select_startup_listener_contexts(udp).is_err());
        let mut candidates = vec![
            explicit("first", "HTTPS", "192.0.2.10"),
            explicit("second", "HTTP", "192.0.2.11"),
            candidate(&pending, true),
        ];
        if reverse {
            candidates.reverse();
        }
        assert!(select_startup_listener_contexts(candidates).is_err());
    }
    let mut inherited = candidate(&pending, true);
    inherited.context.bind_ip = "192.0.2.11".parse().unwrap();
    assert!(select_startup_listener_contexts(vec![explicit("web", "HTTP", "192.0.2.11"), inherited,]).is_err());
}

#[test]
fn startup_excludes_policy_conflicts_but_keeps_recoverable_native_tls() {
    let mut gateway = startup_gateway("tls", "HTTPS");
    let conditions = &mut gateway
        .spec
        .current_status
        .as_mut()
        .unwrap()
        .listeners
        .as_mut()
        .unwrap()[0]
        .conditions;
    let mut programmed = conditions[0].clone();
    programmed.type_ = "Programmed".into();
    programmed.status = "False".into();
    programmed.reason = "Invalid".into();
    conditions.push(programmed);
    assert_eq!(priority(&gateway), Some(true));
    let conditions = &mut gateway
        .spec
        .current_status
        .as_mut()
        .unwrap()
        .listeners
        .as_mut()
        .unwrap()[0]
        .conditions;
    let accepted = conditions
        .iter_mut()
        .find(|condition| condition.type_ == "Accepted")
        .unwrap();
    accepted.status = "False".into();
    accepted.reason = "SharedListenerPolicyConflict".into();
    assert_eq!(priority(&gateway), None);
    let conditions = &mut gateway
        .spec
        .current_status
        .as_mut()
        .unwrap()
        .listeners
        .as_mut()
        .unwrap()[0]
        .conditions;
    conditions
        .iter_mut()
        .find(|condition| condition.type_ == "Accepted")
        .unwrap()
        .reason = "Invalid".into();
    let mut conflicted = conditions[0].clone();
    conflicted.type_ = "Conflicted".into();
    conflicted.status = "True".into();
    conditions.push(conflicted);
    assert_eq!(priority(&gateway), None);
}

#[test]
fn parse_enable_http2_annotation_preserves_frontend_policy() {
    let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "http2-policy"},
        "spec": {"gatewayClassName": "public"}
    }))
    .unwrap();
    assert!(parse_enable_http2_annotation(&gateway));
    gateway.metadata.annotations = Some(Default::default());
    assert!(parse_enable_http2_annotation(&gateway));
    for (value, enabled) in [
        ("false", false),
        ("FALSE", false),
        ("FaLsE", false),
        ("0", false),
        ("no", false),
        ("NO", false),
        ("No", false),
        ("off", false),
        ("OFF", false),
        ("OfF", false),
        ("true", true),
        ("TRUE", true),
        ("1", true),
        ("arbitrary", true),
        ("", true),
        (" false ", true),
    ] {
        gateway.metadata.annotations.as_mut().unwrap().insert(
            edgion_resources::constants::annotations::edgion::ENABLE_HTTP2.into(),
            value.into(),
        );
        assert_eq!(parse_enable_http2_annotation(&gateway), enabled, "value: {value:?}");
    }
}

#[test]
fn inherited_ipv6_and_explicit_ipv4_wildcard_are_distinct_but_overlaps_still_fail() {
    use edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP;
    let web = startup_gateway("web", "HTTP");
    for protocol in ["TCP", "HTTP"] {
        let mut explicit = startup_gateway("explicit", protocol);
        explicit.metadata.annotations = Some(BTreeMap::from([(LOCAL_BIND_IP.into(), "0.0.0.0".into())]));
        for reverse in [false, true] {
            for ip in ["::1", "::", "0.0.0.0", "192.0.2.4"] {
                for fallback in [true, false] {
                    let mut inherited = candidate(&web, false);
                    inherited.context.bind_ip = ip.parse().unwrap();
                    let mut candidates = vec![inherited, candidate(&explicit, fallback)];
                    if reverse {
                        candidates.reverse();
                    }
                    let result = select_startup_listener_contexts(candidates);
                    if ip == "::1" && protocol == "TCP" {
                        assert_eq!(result.unwrap().contexts.len(), 2);
                    } else {
                        assert!(result.is_err(), "{ip} must not silently merge {protocol}");
                    }
                }
            }
        }
    }
}

#[test]
fn same_port_distinct_host_ips_are_independent() {
    let first = "192.0.2.10:8080".parse().unwrap();
    let second = "192.0.2.11:8080".parse().unwrap();
    let wildcard = "0.0.0.0:8080".parse().unwrap();
    assert!(!socket_bindings_overlap(first, false, second, false));
    assert!(socket_bindings_overlap(wildcard, false, first, false));
    assert!(socket_bindings_overlap(first, false, first, false));
    assert!(!socket_bindings_overlap(first, false, first, true));
    assert!(!socket_bindings_overlap(
        wildcard,
        false,
        "[::1]:8080".parse().unwrap(),
        false
    ));
    assert!(socket_bindings_overlap(
        "[::]:8080".parse().unwrap(),
        false,
        first,
        false
    ));
    assert!(socket_bindings_overlap(
        first,
        false,
        "[::ffff:192.0.2.10]:8080".parse().unwrap(),
        false
    ));
}

#[tokio::test(start_paused = true)]
async fn startup_refreshes_late_class_admission_before_selecting_either_protocol() {
    for protocols in [["TCP", "HTTP"], ["HTTP", "TCP"]] {
        let mut gateways = vec![
            startup_gateway("first", protocols[0]),
            startup_gateway("second", protocols[1]),
        ];
        let mut attempts = 0;
        let snapshot = StartupGateways::wait_for_admission(|| {
            for (i, gateway) in gateways.iter_mut().enumerate() {
                gateway.spec.shared_listener_admission_pending = i >= attempts;
            }
            if attempts == 2 {
                let conditions = &mut gateways[1]
                    .spec
                    .current_status
                    .as_mut()
                    .unwrap()
                    .listeners
                    .as_mut()
                    .unwrap()[0]
                    .conditions;
                let mut conflict = conditions[0].clone();
                conflict.type_ = "Conflicted".into();
                conflict.status = "True".into();
                conflict.reason = "ProtocolConflict".into();
                conditions.push(conflict);
            }
            attempts += 1;
            let mut reads = 0;
            StartupGateways::capture(get_listener_gateway_info_store().snapshot(), gateways.clone(), |_| {
                reads += 1;
                assert_eq!(reads, 1, "resolve a shared class only once per snapshot");
                Ok(Some("late".into()))
            })
        })
        .await
        .unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(snapshot.configs["shared"].as_ref().unwrap().as_deref(), Some("late"));
        let candidates = snapshot
            .gateways
            .iter()
            .filter_map(|gateway| priority(gateway).map(|priority| candidate(gateway, priority)))
            .collect();
        let selected = select_startup_listener_contexts(candidates).unwrap();
        assert_eq!(selected.contexts.len(), 1);
        assert_eq!(selected.contexts[0].listener.protocol, protocols[0]);
    }
}

#[tokio::test(start_paused = true)]
async fn startup_skips_missing_targets_but_bounds_pending_admission_for_usable_classes() {
    let mut pending = startup_gateway("pending", "HTTP");
    pending.spec.shared_listener_admission_pending = true;
    let skipped = StartupGateways::capture(
        get_listener_gateway_info_store().snapshot(),
        vec![pending.clone()],
        |_| anyhow::bail!("missing"),
    )
    .unwrap();
    assert!(skipped.configs["shared"].is_err());
    let result = StartupGateways::wait_for_admission(|| {
        StartupGateways::capture(
            get_listener_gateway_info_store().snapshot(),
            vec![pending.clone()],
            |_| Ok(None),
        )
    })
    .await;
    assert!(result.err().unwrap().to_string().contains("shared listener admission"));
}

#[tokio::test(start_paused = true)]
async fn startup_filters_preloaded_alias_when_its_class_disappears() {
    use crate::plugins::publication::{global_publisher, ConnectionView};
    use crate::plugins::stream::StreamPluginConnectionFilter;
    use edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP;

    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::server::base::tests",
        "startup_filters_preloaded_alias_when_its_class_disappears",
        "EDGION_PRELOADED_ALIAS_CHILD",
        "admission",
        || async {
            let handler = crate::runtime::create_gateway_handler();
            let store = get_listener_gateway_info_store();
            for explicit in [false, true] {
                store.rebuild(&[]);
                let mut a = startup_gateway("a", "HTTP");
                let mut b = startup_gateway("b", "HTTP");
                b.spec.gateway_class_name = "missing".into();
                for gateway in [&mut a, &mut b] {
                    let host = format!("{}.test", gateway.name_any());
                    gateway.spec.listeners.as_mut().unwrap()[0].hostname = Some(host);
                }
                let wildcard = if explicit { &mut a } else { &mut b };
                wildcard.metadata.annotations = Some([(LOCAL_BIND_IP.into(), "0.0.0.0".into())].into());
                let alias = HashMap::from([(b.key_name(), Arc::new(b.clone()))]);
                let mut both = alias.clone();
                both.insert(a.key_name(), Arc::new(a.clone()));
                handler.full_set(&both);
                let startup = StartupGateways::capture(store.snapshot(), vec![a.clone(), b.clone()], |class| {
                    anyhow::ensure!(class == "shared", "missing class");
                    Ok(None)
                })
                .unwrap();
                let candidates = startup
                    .gateways
                    .iter()
                    .filter(|g| startup.configs[&g.spec.gateway_class_name].is_ok())
                    .map(|g| candidate(g, priority(g).unwrap()))
                    .collect();
                let selected = select_startup_listener_contexts(candidates).unwrap().contexts;
                assert_eq!(selected.len(), 1);
                let key = &selected[0].listener_key;
                let publisher = global_publisher();
                assert!(publisher
                    .snapshot()
                    .listener_index(key)
                    .unwrap()
                    .get_gateway(&b.key_name())
                    .is_some());
                {
                    let _guard = crate::routes::tcp::get_global_tcp_route_managers().lock_rebuild();
                    GatewayBase::register_startup_listeners(&startup.inventory, &startup.gateways, &selected).unwrap();
                }
                let publication = publisher.snapshot();
                let admitted = publication.listener_index(key).unwrap();
                assert!(admitted.get_gateway(&a.key_name()).is_some());
                assert!(admitted.get_gateway(&b.key_name()).is_none());
                handler.partial_update(HashMap::new(), HashMap::new(), [a.key_name()].into());
                let filter = StreamPluginConnectionFilter::new(key.clone(), 8443);
                for replay in [false, true] {
                    if replay {
                        handler.full_set(&alias);
                    }
                    let publication = publisher.snapshot();
                    assert!(publication.listener_index(key).is_none());
                    assert!(matches!(publication.connection(key), ConnectionView::Unavailable));
                    assert!(filter.accept(None, 1).await.is_none());
                }
            }
        },
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn tcp_startup_waits_for_publication_and_retires_on_dedicated_scope_loss() {
    crate::test_subprocess::assert_in_subprocess_async(
        "runtime::server::base::tests",
        "tcp_startup_waits_for_publication_and_retires_on_dedicated_scope_loss",
        "EDGION_TCP_STARTUP_SCOPE_CHILD",
        "tcp",
        || async {
            let mut gateway = startup_gateway("edge", "TCP");
            gateway.metadata.uid = Some("original".into());
            let handler = crate::runtime::create_scoped_gateway_handler(
                Some(gateway.key_name()),
                gateway.metadata.uid.clone(),
                Arc::default(),
            );
            let batch = |gw: &Gateway| HashMap::from([(gw.key_name(), Arc::new(gw.clone()))]);
            handler.full_set(&batch(&gateway));
            let runtime = get_global_proxy_protocol_policy_runtime();
            let client = ConfigClient::new("test".into(), "test".into());
            runtime.observe_snapshot([&gateway]);
            let mut startup = Box::pin(StartupGateways::load(&client));
            assert!(futures::poll!(&mut startup).is_pending());
            runtime.finish_publication();
            let captured = startup.await.unwrap();
            assert_eq!(captured.gateways.len(), 1);
            let addr = resolve_listener_addr(&gateway, 8443);
            let key = ListenerKey::new(addr, "TCP");
            let managers = crate::routes::tcp::get_global_tcp_route_managers();
            let original = managers
                .register_listener(&key, addr, &gateway, &captured.inventory)
                .unwrap();
            let mut replacement = gateway.clone();
            replacement.metadata.uid = Some("other".into());
            handler.partial_update(HashMap::new(), batch(&replacement), Default::default());
            assert_eq!(managers.stats().binding_count, 0);
            handler.full_set(&batch(&gateway));
            assert!(!Arc::ptr_eq(&original, &managers.get_or_create_listener_manager(&key)));
        },
    )
    .await;
}

#[test]
fn startup_parameters_validate_before_any_target_read() {
    use serde_json::json;
    let valid = json!({"metadata":{"name":"class"},"spec":{"controllerName":"example.net/controller","parametersRef":{"group":"edgion.io","kind":"EdgionGatewayConfig","name":"config"}}});
    for (field, value) in [
        ("group", "wrong.io"),
        ("kind", "Secret"),
        ("name", "bad/name"),
        ("name", ""),
        ("namespace", ""),
        ("namespace", "default"),
    ] {
        let mut raw = valid.clone();
        raw["spec"]["parametersRef"][field] = json!(value);
        let class = serde_json::from_value(raw).unwrap();
        assert!(resolve_gateway_config_name(&class, |_| panic!("invalid reference queried target")).is_err());
    }
    let mut class: GatewayClass = serde_json::from_value(valid).unwrap();
    let mut reads = Vec::new();
    assert_eq!(
        resolve_gateway_config_name(&class, |name| {
            reads.push(name.to_owned());
            true
        })
        .unwrap(),
        Some("config".into())
    );
    assert_eq!(reads, ["config"]);
    assert!(resolve_gateway_config_name(&class, |_| false).is_err());
    class.spec.parameters_ref = None;
    assert!(
        resolve_gateway_config_name(&class, |_| panic!("defaults queried target"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn admitted_tls_modes_must_match_but_a_skipped_fallback_cannot_block_startup() {
    let terminate = startup_gateway("terminate", "TLS");
    let mut passthrough = startup_gateway("passthrough", "TLS");
    passthrough.spec.listeners.as_mut().unwrap()[0].tls =
        Some(serde_json::from_value(serde_json::json!({"mode":"Passthrough"})).unwrap());
    for reverse in [false, true] {
        let mut candidates = vec![candidate(&terminate, false), candidate(&passthrough, false)];
        if reverse {
            candidates.reverse();
        }
        assert!(select_startup_listener_contexts(candidates).is_err());
    }
    let selection =
        select_startup_listener_contexts(vec![candidate(&passthrough, true), candidate(&terminate, false)]).unwrap();
    assert_eq!(selection.contexts.len(), 1);
    assert_eq!(selection.contexts[0].gateway_name, "terminate");
}

#[test]
fn startup_requires_one_config_target_per_physical_listener() {
    for protocol in ["HTTP", "HTTPS", "TLS"] {
        let make = |name: &str, target, fallback| {
            let mut candidate = candidate(&startup_gateway(name, protocol), fallback);
            candidate.context.egc = crate::config::bind_gateway_config(target);
            candidate
        };
        let owner = || make("owner", Some("default"), false);
        for other in [None, Some("other")] {
            for reversed in [false, true] {
                let mut peers = vec![owner(), make("peer", other, false)];
                if reversed {
                    peers.reverse();
                }
                assert!(select_startup_listener_contexts(peers).is_err());
            }
            let selected = select_startup_listener_contexts(vec![make("fallback", other, true), owner()]).unwrap();
            assert_eq!(selected.contexts[0].gateway_name, "owner");
            assert!(selected.retained.values().next().unwrap().co_owners.is_empty());
        }
        let selected = select_startup_listener_contexts(vec![owner(), make("peer", Some("default"), false)]).unwrap();
        assert_eq!(selected.contexts.len(), 1);
        assert_eq!(selected.retained.values().next().unwrap().co_owners.len(), 1);
    }
}
