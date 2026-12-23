use super::{
    assigned_service_addresses, classify_dedicated_addresses, compute_supported_kinds, dedicated_gateway_service_name,
    derive_gateway_addresses, gateway_plugin_ref_errors, gateway_service_lookup_candidates, has_all_ca_refs_invalid,
    requested_addresses_match_assigned, resolve_inbound_proxy_protocol, validate_gateway_dns_resolver_ref,
    validate_gateway_stream_plugin_ref, validate_listener_resolved_refs, DedicatedAddressState, GatewayHandler,
};
use crate::conf_mgr::sync_runtime::resource_processor::{
    frontend_ca_ref::{FrontendCaSourceKey, FrontendCaSourceKind},
    HandlerContext, ProcessResult, ProcessorHandler, ResourceProcessor, ResourceRef,
};
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::constants::app::GATEWAY_NAME;
use edgion_resources::prelude_resources::{EdgionConfigData, Gateway};
use edgion_resources::resources::common::{ParentReference, SecretObjectReference};
use edgion_resources::resources::edgion_tls::{EdgionTls, EdgionTlsSpec};
use edgion_resources::resources::gateway::{
    AllowedRoutes, FrontendCACertificateRef, FrontendCAResolutionError, FrontendCASourceIdentity, FrontendCASourceKind,
    FrontendMatcherEligibility, FrontendTLSValidation, FrontendValidationMode, GatewayBackendTLS, GatewayFrontendTLS,
    GatewayFrontendTLSDefault, GatewayFrontendTLSPerPort, GatewaySpec, GatewaySpecTLS, GatewayTLSConfig,
    GatewayTlsMode, Listener as GatewayListener, ResolvedFrontendCAReference, ResolvedServingCertificateReference,
    RouteGroupKind, ServingCertificateSourceIdentity,
};
use edgion_resources::resources::proxy_protocol::{
    CanonicalProxyProtocolTrustPolicy, ProxyProtocolConfigErrorCode, ProxyProtocolPolicySourceKind,
    ResolvedInboundProxyProtocol,
};
use edgion_resources::ResourceKind;
use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use k8s_openapi::ByteString;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

#[tokio::test]
async fn gateway_rejects_invalid_local_bind_ip() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge", "namespace": "demo", "annotations": {"edgion.io/local-bind-ip": "not-an-ip"}},
        "spec": {"gatewayClassName": "test", "listeners": [{"name": "http", "port": 80, "protocol": "HTTP"}]}
    }))
    .unwrap();
    let handler = GatewayHandler::new(None, None);
    assert!(handler
        .validate(&gateway, &ctx)
        .iter()
        .any(|error| error.contains("local-bind-ip")));
    let ProcessResult::Continue(gateway) = handler.parse(gateway, &ctx).await else {
        panic!("invalid Gateway must be retained for status reporting");
    };
    assert!(gateway.spec.listeners.is_none());
}

#[tokio::test]
async fn canonical_gateway_unsupported_field_sets_invalid_status_and_withdraws_listeners() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);
    let gateway: Gateway = serde_json::from_value(serde_json::json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
        "metadata": {"name": "edge", "namespace": "demo"},
        "spec": {"gatewayClassName": "test",
            "listeners": [{"name": "http", "port": 80, "protocol": "HTTP"}],
            "infrastructure": {"labels": {"team": "web"}}}
    }))
    .unwrap();
    let errors = handler.validate(&gateway, &ctx);
    assert_eq!(errors, ["spec.infrastructure is unsupported"]);
    let ProcessResult::Continue(mut gateway) = handler.parse(gateway, &ctx).await else {
        panic!("Gateway parse must retain the object for status reporting");
    };
    assert!(gateway.spec.listeners.is_none());
    handler.update_status(&mut gateway, &ctx, &errors);
    assert!(gateway
        .status
        .as_ref()
        .unwrap()
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "False"));
    handler.finalize_transport(&mut gateway, &ctx);
    assert!(gateway.spec.infrastructure.is_none());

    gateway.spec.listeners = Some(vec![GatewayListener {
        name: "http".into(),
        hostname: None,
        port: 80,
        protocol: "HTTP".into(),
        tls: None,
        allowed_routes: None,
    }]);
    let errors = handler.validate(&gateway, &ctx);
    assert!(errors.is_empty());
    let ProcessResult::Continue(mut corrected) = handler.parse(gateway, &ctx).await else {
        panic!("Corrected Gateway must parse");
    };
    handler.update_status(&mut corrected, &ctx, &errors);
    assert!(corrected.spec.listeners.is_some());
    assert!(corrected
        .status
        .as_ref()
        .unwrap()
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "True"));
}

#[test]
fn invalid_infrastructure_parameters_use_gateway_api_reason() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);
    let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
            "metadata": {"name": "edge", "namespace": "demo"},
            "spec": {"gatewayClassName": "test",
                "listeners": [{"name": "http", "port": 80, "protocol": "HTTP"}],
                "infrastructure": {"parametersRef": {"group": "invalid.io", "kind": "InvalidParameters", "name": "invalid"}}}
        }))
        .unwrap();
    let errors = handler.validate(&gateway, &ctx);
    handler.update_status(&mut gateway, &ctx, &errors);
    let accepted = gateway
        .status
        .unwrap()
        .conditions
        .unwrap()
        .into_iter()
        .find(|condition| condition.type_ == "Accepted")
        .unwrap();
    assert_eq!(
        (accepted.status.as_str(), accepted.reason.as_str()),
        ("False", "InvalidParameters")
    );
}

#[test]
fn unsupported_protocol_only_invalidates_its_listener() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);
    for (with_http, expected_gateway_status) in [(false, "False"), (true, "True")] {
        let mut listeners = vec![serde_json::json!({"name": "invalid", "port": 1111, "protocol": "INVALID"})];
        if with_http {
            listeners.push(serde_json::json!({"name": "http", "port": 80, "protocol": "HTTP"}));
        }
        let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
            "metadata": {"name": "edge", "namespace": "demo"},
            "spec": {"gatewayClassName": "test", "listeners": listeners}
        }))
        .unwrap();
        let errors = handler.validate(&gateway, &ctx);
        assert!(errors.is_empty());
        handler.update_status(&mut gateway, &ctx, &errors);
        let status = gateway.status.unwrap();
        let accepted = status
            .conditions
            .as_ref()
            .unwrap()
            .iter()
            .find(|condition| condition.type_ == "Accepted")
            .unwrap();
        assert_eq!(
            (accepted.status.as_str(), accepted.reason.as_str()),
            (expected_gateway_status, "ListenersNotValid")
        );
        let programmed = status
            .conditions
            .as_ref()
            .unwrap()
            .iter()
            .find(|condition| condition.type_ == "Programmed")
            .unwrap();
        assert_eq!(programmed.status, expected_gateway_status);
        for listener in status.listeners.unwrap() {
            let accepted = listener
                .conditions
                .iter()
                .find(|condition| condition.type_ == "Accepted")
                .unwrap();
            if listener.name == "invalid" {
                assert_eq!(
                    (accepted.status.as_str(), accepted.reason.as_str()),
                    ("False", "UnsupportedProtocol")
                );
                assert!(listener.supported_kinds.is_empty());
            } else {
                assert_eq!(
                    (accepted.status.as_str(), accepted.reason.as_str()),
                    ("True", "Accepted")
                );
            }
            let programmed = listener
                .conditions
                .iter()
                .find(|condition| condition.type_ == "Programmed")
                .unwrap();
            assert_eq!(
                programmed.status,
                if listener.name == "invalid" { "False" } else { "True" }
            );
        }
    }
}

#[test]
fn unadvertised_tls_terminate_has_no_supported_kinds() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);
    for tls in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!({"certificateRefs": [{"name": "cert"}]}),
        serde_json::json!({"mode": "Terminate", "certificateRefs": [{"name": "cert"}]}),
    ] {
        let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
            "metadata": {"name": "edge", "namespace": "demo"},
            "spec": {
                "gatewayClassName": "test",
                "listeners": [{
                    "name": "tls-terminate", "port": 443, "protocol": "TLS",
                    "tls": tls
                }]
            }
        }))
        .unwrap();
        let errors = handler.validate(&gateway, &ctx);
        handler.update_status(&mut gateway, &ctx, &errors);
        let listener = &gateway.status.unwrap().listeners.unwrap()[0];
        let accepted = listener
            .conditions
            .iter()
            .find(|condition| condition.type_ == "Accepted")
            .unwrap();
        assert_eq!(
            (accepted.status.as_str(), accepted.reason.as_str()),
            ("False", "UnsupportedValue")
        );
        assert!(listener.supported_kinds.is_empty());
        assert!(listener
            .conditions
            .iter()
            .any(|condition| condition.type_ == "Programmed" && condition.status == "False"));
    }
}

#[tokio::test]
async fn gateway_address_without_value_is_status_rejected_and_recovers() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);
    let source = serde_json::json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
        "metadata": {"name": "edge", "namespace": "demo"},
        "spec": {"gatewayClassName": "test", "addresses": [{"type": "IPAddress"}],
            "listeners": [{"name": "http", "port": 80, "protocol": "HTTP"}]}
    });
    let gateway: Gateway = serde_json::from_value(source.clone()).unwrap();
    let errors = handler.validate(&gateway, &ctx);
    assert_eq!(
        errors,
        ["spec.addresses contains an address without value, which Edgion cannot advertise"]
    );
    let ProcessResult::Continue(mut rejected) = handler.parse(gateway, &ctx).await else {
        panic!("unsupported address must remain available for status");
    };
    assert!(rejected.spec.listeners.is_none());
    assert_eq!(ctx.runtime().listener_port_manager.stats().1, 0);
    handler.update_status(&mut rejected, &ctx, &errors);
    let status = rejected.status.as_ref().unwrap();
    assert!(status
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "False"));
    assert!(status.addresses.as_ref().unwrap().is_empty());

    let mut corrected_source = source;
    corrected_source["spec"]["addresses"][0]["value"] = serde_json::json!("192.0.2.1");
    let corrected: Gateway = serde_json::from_value(corrected_source).unwrap();
    let errors = handler.validate(&corrected, &ctx);
    assert!(errors.is_empty());
    let ProcessResult::Continue(mut corrected) = handler.parse(corrected, &ctx).await else {
        panic!("corrected Gateway must parse");
    };
    assert_eq!(ctx.runtime().listener_port_manager.stats().1, 1);
    handler.update_status(&mut corrected, &ctx, &errors);
    assert!(corrected
        .status
        .as_ref()
        .unwrap()
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "True"));
}

fn make_test_gateway(ns: &str) -> Gateway {
    Gateway {
        metadata: kube::core::ObjectMeta {
            namespace: Some(ns.to_string()),
            ..Default::default()
        },
        spec: GatewaySpec {
            shared_listener_admission_pending: false,
            current_status: None,
            gateway_class_name: "test".to_string(),
            listeners: None,
            addresses: None,
            tls: None,
            allowed_listeners: None,
            infrastructure: None,
            default_scope: None,
            resolved_inbound_proxy_protocol: Default::default(),
        },
        status: None,
    }
}

#[test]
fn supported_kinds_intersect_explicit_kinds_with_listener_protocol() {
    let listener = GatewayListener {
        name: "http".to_string(),
        hostname: None,
        port: 80,
        protocol: "HTTP".to_string(),
        tls: None,
        allowed_routes: Some(AllowedRoutes {
            namespaces: None,
            kinds: Some(vec![
                RouteGroupKind {
                    group: None,
                    kind: "HTTPRoute".to_string(),
                },
                RouteGroupKind {
                    group: None,
                    kind: "TLSRoute".to_string(),
                },
            ]),
        }),
    };

    let (supported, errors) = compute_supported_kinds(&listener);
    assert_eq!(supported.len(), 1);
    assert_eq!(supported[0].kind, "HTTPRoute");
    assert_eq!(errors.len(), 1);
    assert!(matches!(
        &errors[0],
        super::GatewayResolvedRefsError::InvalidRouteKind { kind, protocol, .. }
            if kind == "TLSRoute" && protocol == "HTTP"
    ));
}

fn proxy_protocol_test_context(runtime: Arc<ControllerRuntime>) -> HandlerContext {
    HandlerContext::new(None, None, Default::default(), 5, 20, runtime)
}

#[tokio::test]
async fn conflict_status_messages_converge_across_repeated_reconciliation() {
    use crate::conf_mgr::sync_runtime::resource_processor::status_diff::status_semantically_changed;

    for with_proxy_conflict in [false, true] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = proxy_protocol_test_context(runtime);
        let handler = GatewayHandler::new(None, None);
        if with_proxy_conflict {
            let peer = make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#);
            assert!(matches!(handler.parse(peer, &ctx).await, ProcessResult::Continue(_)));
        }
        // Distinct protocols keep each (port, protocol, hostname) tuple
        // unique, as required by Gateway API admission. The controller's
        // socket-level conflict detector still reports this combination.
        let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "default", "name": "conflicts", "generation": 1},
            "spec": {"gatewayClassName": "test", "listeners": [
                {"name": "z-http", "port": 80, "protocol": "HTTP"},
                {"name": "a-tcp", "port": 80, "protocol": "TCP"},
                {"name": "m-tls", "port": 80, "protocol": "TLS", "tls": {"mode": "Passthrough"}}
            ]}
        }))
        .unwrap();
        let mut previous = None::<String>;
        for round in 0..12 {
            gateway.spec.listeners.as_mut().unwrap().rotate_left(1);
            let errors = handler.validate(&gateway, &ctx);
            assert!(errors.is_empty(), "{errors:?}");
            let ProcessResult::Continue(mut computed) = handler.parse(gateway, &ctx).await else {
                panic!("conflicting Gateway must remain observable");
            };
            handler.update_status(&mut computed, &ctx, &errors);
            let status = computed.status.as_ref().unwrap();
            let aggregate = status
                .conditions
                .as_ref()
                .unwrap()
                .iter()
                .find(|condition| condition.type_ == "ListenersNotValid")
                .unwrap();
            assert_eq!(
                aggregate.reason,
                if with_proxy_conflict {
                    "ProxyProtocolPolicyConflict"
                } else {
                    "ListenerConflict"
                }
            );
            let message = &aggregate.message;
            assert!(message.ends_with("[\"a-tcp\", \"m-tls\", \"z-http\"]"), "{message}");
            for listener in status.listeners.as_ref().unwrap() {
                let others = ["a-tcp", "m-tls", "z-http"]
                    .into_iter()
                    .filter(|name| *name != listener.name)
                    .collect::<Vec<_>>()
                    .join(", ");
                let conflict = listener
                    .conditions
                    .iter()
                    .find(|condition| condition.type_ == "Conflicted")
                    .unwrap();
                assert!(
                    conflict.message.contains(&format!("conflicts with: {others}")),
                    "{}: {}",
                    listener.name,
                    conflict.message
                );
            }
            let current = serde_json::to_string(status).unwrap();
            if let Some(previous) = &previous {
                assert!(
                    !status_semantically_changed("Gateway", previous, &current, Some("default")),
                    "round {round}, proxy={with_proxy_conflict}"
                );
            }
            previous = Some(current);
            gateway = computed;
        }
    }
}

fn make_proxy_protocol_gateway(annotation: &str) -> Gateway {
    let mut gateway = make_test_gateway("default");
    gateway.metadata.name = Some("gateway".to_string());
    gateway.metadata.annotations = Some(BTreeMap::from([(
        "edgion.io/inbound-proxy-protocol".to_string(),
        annotation.to_string(),
    )]));
    gateway.spec.listeners = Some(vec![
        GatewayListener {
            name: "http".to_string(),
            hostname: None,
            port: 80,
            protocol: "HTTP".to_string(),
            tls: None,
            allowed_routes: None,
        },
        GatewayListener {
            name: "udp".to_string(),
            hostname: None,
            port: 53,
            protocol: "UDP".to_string(),
            tls: None,
            allowed_routes: None,
        },
    ]);
    gateway
}

#[test]
fn proxy_protocol_omitted_listener_selection_ignores_udp() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime);
    let gateway = make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#);
    let resource_ref = ResourceRef::new(
        ResourceKind::Gateway,
        Some("default".to_string()),
        "gateway".to_string(),
    );

    assert_eq!(
        resolve_inbound_proxy_protocol(&gateway, &ctx, &resource_ref),
        ResolvedInboundProxyProtocol::Ready {
            listener_names: vec!["http".to_string()],
            policy: CanonicalProxyProtocolTrustPolicy::Required {},
            source: ProxyProtocolPolicySourceKind::Inline,
        }
    );
}

#[test]
fn proxy_protocol_explicit_udp_selection_is_invalid_only_for_udp() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime);
    let gateway =
        make_proxy_protocol_gateway(r#"{"source":"inline","listeners":["udp"],"config":{"mode":"required"}}"#);
    let resource_ref = ResourceRef::new(
        ResourceKind::Gateway,
        Some("default".to_string()),
        "gateway".to_string(),
    );

    assert_eq!(
        resolve_inbound_proxy_protocol(&gateway, &ctx, &resource_ref),
        ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::InvalidListenerSelection,
            listener_names: vec!["udp".to_string()],
            reference: None,
        }
    );
}

#[test]
fn proxy_protocol_missing_reference_is_invalid_and_registered() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime.clone());
    let gateway = make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"missing"}}"#);
    let resource_ref = ResourceRef::new(
        ResourceKind::Gateway,
        Some("default".to_string()),
        "gateway".to_string(),
    );

    assert!(matches!(
        resolve_inbound_proxy_protocol(&gateway, &ctx, &resource_ref),
        ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::ReferenceNotFound,
            ..
        }
    ));
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/missing"),
        vec![ResourceRef::new(
            ResourceKind::Gateway,
            Some("default".into()),
            "gateway".into()
        )]
    );
}

#[test]
fn proxy_protocol_same_namespace_reference_resolves_strict_variant() {
    let runtime = Arc::new(ControllerRuntime::default());
    let target: EdgionConfigData = serde_json::from_value(serde_json::json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionConfigData",
        "metadata": {"namespace": "default", "name": "policy"},
        "spec": {
            "enable": true,
            "visibility": "Namespace",
            "data": {"type": "ProxyProtocolTrust", "config": {"mode": "required"}}
        }
    }))
    .unwrap();
    runtime
        .edgion_config_data_store
        .update(HashMap::from([("default/policy".to_string(), target)]), &HashSet::new());
    let ctx = proxy_protocol_test_context(runtime);
    let gateway = make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"policy"}}"#);
    let resource_ref = ResourceRef::new(
        ResourceKind::Gateway,
        Some("default".to_string()),
        "gateway".to_string(),
    );

    assert!(matches!(
        resolve_inbound_proxy_protocol(&gateway, &ctx, &resource_ref),
        ResolvedInboundProxyProtocol::Ready {
            source: ProxyProtocolPolicySourceKind::ResourceRef,
            ..
        }
    ));
}

#[test]
fn proxy_protocol_reference_rejects_target_with_captured_unknown_field() {
    let runtime = Arc::new(ControllerRuntime::default());
    let mut target: EdgionConfigData = serde_json::from_value(serde_json::json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionConfigData",
        "metadata": {"namespace": "default", "name": "policy"},
        "spec": {
            "data": {
                "type": "ProxyProtocolTrust",
                "config": {"mode": "required", "typo": true}
            }
        }
    }))
    .expect("target typo must remain deserializable");
    target.spec.unknown_fields = vec!["data.config.typo".to_string()];
    runtime
        .edgion_config_data_store
        .update(HashMap::from([("default/policy".to_string(), target)]), &HashSet::new());
    let ctx = proxy_protocol_test_context(runtime);
    let mut gateway = make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"policy"}}"#);
    let resource_ref = ResourceRef::new(
        ResourceKind::Gateway,
        Some("default".to_string()),
        "gateway".to_string(),
    );

    gateway.spec.resolved_inbound_proxy_protocol = resolve_inbound_proxy_protocol(&gateway, &ctx, &resource_ref);
    assert!(matches!(
        gateway.spec.resolved_inbound_proxy_protocol,
        ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::ReferenceInvalidPolicy,
            ..
        }
    ));
    GatewayHandler::new(None, None).update_status(&mut gateway, &ctx, &[]);
    let resolved_refs = gateway
        .status
        .unwrap()
        .conditions
        .unwrap()
        .into_iter()
        .find(|condition| condition.type_ == "ResolvedRefs")
        .unwrap();
    assert_eq!(resolved_refs.status, "False");
    assert_eq!(resolved_refs.reason, "InvalidProxyProtocolRef");
}

#[test]
fn proxy_protocol_udp_status_does_not_pollute_unselected_tcp_listener() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime);
    let mut gateway =
        make_proxy_protocol_gateway(r#"{"source":"inline","listeners":["udp"],"config":{"mode":"required"}}"#);
    gateway.spec.resolved_inbound_proxy_protocol = ResolvedInboundProxyProtocol::Invalid {
        code: ProxyProtocolConfigErrorCode::InvalidListenerSelection,
        listener_names: vec!["udp".to_string()],
        reference: None,
    };

    GatewayHandler::new(None, None).update_status(&mut gateway, &ctx, &[]);
    let statuses = gateway.status.unwrap().listeners.unwrap();
    let http = statuses.iter().find(|status| status.name == "http").unwrap();
    let udp = statuses.iter().find(|status| status.name == "udp").unwrap();
    assert_eq!(
        http.conditions
            .iter()
            .find(|condition| condition.type_ == "Accepted")
            .unwrap()
            .status,
        "True"
    );
    let udp_accepted = udp
        .conditions
        .iter()
        .find(|condition| condition.type_ == "Accepted")
        .unwrap();
    assert_eq!(udp_accepted.status, "False");
    assert_eq!(udp_accepted.reason, "InvalidProxyProtocolListener");
}

#[test]
fn proxy_protocol_reference_error_merges_exact_conditions() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime);
    let mut gateway = make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"missing"}}"#);
    gateway.spec.resolved_inbound_proxy_protocol = ResolvedInboundProxyProtocol::Invalid {
        code: ProxyProtocolConfigErrorCode::ReferenceNotFound,
        listener_names: vec!["http".to_string()],
        reference: Some(
            edgion_resources::resources::proxy_protocol::BoundedProxyProtocolReferenceIdentity::new(
                "default".to_string(),
                "missing".to_string(),
            )
            .unwrap(),
        ),
    };

    GatewayHandler::new(None, None).update_status(&mut gateway, &ctx, &[]);
    let status = gateway.status.unwrap();
    assert_eq!(
        status
            .conditions
            .as_ref()
            .unwrap()
            .iter()
            .filter(|condition| condition.type_ == "ResolvedRefs")
            .count(),
        1
    );
    let gateway_resolved = status
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .find(|condition| condition.type_ == "ResolvedRefs")
        .unwrap();
    assert_eq!(gateway_resolved.status, "False");
    assert_eq!(gateway_resolved.reason, "InvalidProxyProtocolRef");

    let listeners = status.listeners.unwrap();
    let http = listeners.iter().find(|listener| listener.name == "http").unwrap();
    let udp = listeners.iter().find(|listener| listener.name == "udp").unwrap();
    assert_eq!(
        http.conditions
            .iter()
            .find(|condition| condition.type_ == "ResolvedRefs")
            .unwrap()
            .reason,
        "InvalidProxyProtocolRef"
    );
    assert_eq!(
        udp.conditions
            .iter()
            .find(|condition| condition.type_ == "ResolvedRefs")
            .unwrap()
            .status,
        "True"
    );
}

#[tokio::test]
async fn proxy_protocol_shared_listener_conflict_syncs_invalid_and_status() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime);
    let handler = GatewayHandler::new(None, None);
    let first = make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#);
    let ProcessResult::Continue(_first) = handler.parse(first, &ctx).await else {
        panic!("first Gateway should continue");
    };

    let mut second = make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#);
    second.metadata.name = Some("second".to_string());
    second.metadata.annotations = None;
    let ProcessResult::Continue(mut second) = handler.parse(second, &ctx).await else {
        panic!("second Gateway should continue");
    };
    assert!(matches!(
        second.spec.resolved_inbound_proxy_protocol,
        ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::SharedListenerConflict,
            ..
        }
    ));

    handler.update_status(&mut second, &ctx, &[]);
    let status = second.status.unwrap();
    let conditions = status.conditions.unwrap();
    assert_eq!(
        conditions
            .iter()
            .find(|condition| condition.type_ == "ListenersNotValid")
            .unwrap()
            .reason,
        "ProxyProtocolPolicyConflict"
    );
    assert_eq!(
        conditions
            .iter()
            .find(|condition| condition.type_ == "Accepted")
            .unwrap()
            .status,
        "True"
    );
    let http = status
        .listeners
        .unwrap()
        .into_iter()
        .find(|listener| listener.name == "http")
        .unwrap();
    let conflicted = http
        .conditions
        .iter()
        .find(|condition| condition.type_ == "Conflicted")
        .unwrap();
    assert_eq!(conflicted.status, "True");
    assert_eq!(conflicted.reason, "ProxyProtocolPolicyConflict");
}

#[tokio::test]
async fn proxy_protocol_primary_invalid_survives_shared_conflict() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime);
    let handler = GatewayHandler::new(None, None);
    let first = make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#);
    let ProcessResult::Continue(_first) = handler.parse(first, &ctx).await else {
        panic!("first Gateway should continue");
    };

    let mut second =
        make_proxy_protocol_gateway(r#"{"source":"inline","listeners":["udp"],"config":{"mode":"required"}}"#);
    second.metadata.name = Some("second".to_string());
    let ProcessResult::Continue(mut second) = handler.parse(second, &ctx).await else {
        panic!("second Gateway should continue");
    };
    assert!(matches!(
        second.spec.resolved_inbound_proxy_protocol,
        ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::InvalidListenerSelection,
            ..
        }
    ));

    handler.update_status(&mut second, &ctx, &[]);
    let status = second.status.unwrap();
    let conditions = status.conditions.unwrap();
    assert_eq!(
        conditions
            .iter()
            .find(|condition| condition.type_ == "Accepted")
            .unwrap()
            .reason,
        "InvalidProxyProtocolConfig"
    );
    assert_eq!(
        conditions
            .iter()
            .find(|condition| condition.type_ == "ListenersNotValid")
            .unwrap()
            .reason,
        "ProxyProtocolPolicyConflict"
    );
    let listeners = status.listeners.unwrap();
    assert_eq!(
        listeners
            .iter()
            .find(|listener| listener.name == "udp")
            .unwrap()
            .conditions
            .iter()
            .find(|condition| condition.type_ == "Accepted")
            .unwrap()
            .reason,
        "InvalidProxyProtocolListener"
    );
    assert_eq!(
        listeners
            .iter()
            .find(|listener| listener.name == "http")
            .unwrap()
            .conditions
            .iter()
            .find(|condition| condition.type_ == "Conflicted")
            .unwrap()
            .reason,
        "ProxyProtocolPolicyConflict"
    );
}

#[tokio::test]
async fn proxy_protocol_conflict_precedes_mixed_tls_and_port_conflict() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime);
    let handler = GatewayHandler::new(None, None);
    let tls = |name: &str, mode: GatewayTlsMode| GatewayListener {
        name: name.to_string(),
        hostname: None,
        port: 443,
        protocol: "TLS".to_string(),
        tls: Some(GatewayTLSConfig {
            mode: Some(mode),
            certificate_refs: None,
            options: None,
            resolved_certificate_refs: None,
            frontend_validation: None,
            resolved_frontend_ca_refs: None,
            frontend_matcher_eligibility: None,
        }),
        allowed_routes: None,
    };

    let mut first = make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#);
    first.spec.listeners = Some(vec![tls("tls", GatewayTlsMode::Passthrough)]);
    let ProcessResult::Continue(_first) = handler.parse(first, &ctx).await else {
        panic!("first Gateway should continue");
    };

    let mut second = make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#);
    second.metadata.name = Some("second".to_string());
    second.metadata.annotations = None;
    second.spec.listeners = Some(vec![
        tls("terminate", GatewayTlsMode::Terminate),
        tls("passthrough", GatewayTlsMode::Passthrough),
    ]);
    let ProcessResult::Continue(mut second) = handler.parse(second, &ctx).await else {
        panic!("second Gateway should continue");
    };
    handler.update_status(&mut second, &ctx, &[]);

    let status = second.status.unwrap();
    let gateway_conflict = status
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .find(|condition| condition.type_ == "ListenersNotValid")
        .unwrap();
    assert_eq!(gateway_conflict.reason, "ProxyProtocolPolicyConflict");
    assert!(gateway_conflict.message.contains("port conflicts"));
    for listener in status.listeners.unwrap() {
        let conflicted = listener
            .conditions
            .iter()
            .find(|condition| condition.type_ == "Conflicted")
            .unwrap();
        assert_eq!(conflicted.reason, "ProxyProtocolPolicyConflict");
        assert!(conflicted.message.contains("mixed TLS"));
        assert!(conflicted.message.contains("port conflict"));
        assert_eq!(
            listener
                .conditions
                .iter()
                .find(|condition| condition.type_ == "Accepted")
                .unwrap()
                .reason,
            "ProtocolConflict"
        );
    }
}

fn make_gateway_with_annotation(ns: &str, annotation_value: &str) -> Gateway {
    let mut gw = make_test_gateway(ns);
    gw.metadata.name = Some("stream-gateway".into());
    let mut annotations = BTreeMap::new();
    annotations.insert(
        "edgion.io/edgion-stream-plugins".to_string(),
        annotation_value.to_string(),
    );
    gw.metadata.annotations = Some(annotations);
    gw
}

#[test]
fn validate_stream_plugin_ref_no_annotation_returns_none() {
    let runtime = ControllerRuntime::default();
    let gw = make_test_gateway("default");
    assert!(validate_gateway_stream_plugin_ref(&gw, &runtime).is_none());
}

#[test]
fn validate_stream_plugin_ref_empty_annotation_returns_none() {
    let runtime = ControllerRuntime::default();
    let gw = make_gateway_with_annotation("default", "  ");
    assert!(validate_gateway_stream_plugin_ref(&gw, &runtime).is_none());
}

#[test]
fn validate_stream_plugin_ref_missing_resource_returns_error() {
    let runtime = ControllerRuntime::default();
    let gw = make_gateway_with_annotation("default", "my-stream");
    let result = validate_gateway_stream_plugin_ref(&gw, &runtime);
    assert!(result.is_some());
    assert!(result.unwrap().contains("default/my-stream"));
}

#[test]
fn validate_stream_plugin_ref_fallback_to_gateway_ns() {
    let runtime = ControllerRuntime::default();
    let gw = make_gateway_with_annotation("my-ns", "my-stream");
    let result = validate_gateway_stream_plugin_ref(&gw, &runtime);
    assert!(result.is_some());
    assert!(result.unwrap().contains("my-ns/my-stream"));
}

fn make_gateway_with_dns_resolver_ref(ns: &str, reference: &str) -> Gateway {
    let mut gw = make_test_gateway(ns);
    gw.metadata.name = Some("dns-gateway".into());
    let mut annotations = BTreeMap::new();
    annotations.insert("edgion.io/dns-resolver-ref".to_string(), reference.to_string());
    gw.metadata.annotations = Some(annotations);
    gw
}

#[test]
fn validate_dns_resolver_ref_no_annotation_returns_none() {
    let runtime = ControllerRuntime::default();
    let gw = make_test_gateway("default");
    assert!(validate_gateway_dns_resolver_ref(&gw, &runtime).is_none());
}

#[test]
fn validate_dns_resolver_ref_same_namespace_is_allowed() {
    // A same-namespace ref is never grant-gated.
    let runtime = ControllerRuntime::default();
    let gw = make_gateway_with_dns_resolver_ref("app", "app/aliyun");
    assert!(validate_gateway_dns_resolver_ref(&gw, &runtime).is_none());
}

#[test]
fn validate_dns_resolver_ref_cross_namespace_without_grant_is_denied() {
    // Empty ref_grant_store + default (enabled) validation → cross-ns denied.
    let runtime = ControllerRuntime::default();
    let gw = make_gateway_with_dns_resolver_ref("app", "dns/aliyun");
    let result = validate_gateway_dns_resolver_ref(&gw, &runtime);
    assert!(
        result.is_some(),
        "cross-namespace ref without a ReferenceGrant must be denied"
    );
    let msg = result.unwrap();
    assert!(msg.contains("dns/aliyun"), "message must name the ref, got: {msg}");
    assert!(
        msg.contains("not permitted"),
        "message must state the denial, got: {msg}"
    );
}

#[test]
fn resolve_gateway_stream_plugin_ref_rejects_qualified_name() {
    let error = resolve_gateway_stream_plugin_ref("other-ns/my-plugin", "default").unwrap_err();
    assert!(error.contains("unqualified resource name"));
}

#[test]
fn resolve_gateway_stream_plugin_ref_uses_gateway_ns() {
    assert_eq!(
        resolve_gateway_stream_plugin_ref("my-plugin", "default").unwrap(),
        "default/my-plugin"
    );
}

#[test]
fn validate_stream_plugin_ref_rejects_qualified_name() {
    let runtime = ControllerRuntime::default();
    let gw = make_gateway_with_annotation("default", "other-ns/my-plugin");
    let error = validate_gateway_stream_plugin_ref(&gw, &runtime).unwrap();
    assert!(error.contains("unqualified resource name"));
}

fn listener_with_ca_refs(refs: Vec<(&str, &str)>) -> GatewayListener {
    let ca_refs = refs
        .into_iter()
        .map(|(ns, name)| FrontendCACertificateRef {
            group: String::new(),
            kind: "Secret".to_string(),
            name: name.to_string(),
            namespace: Some(ns.to_string()),
        })
        .collect();
    GatewayListener {
        name: "https".to_string(),
        hostname: None,
        port: 443,
        protocol: "HTTPS".to_string(),
        tls: Some(GatewayTLSConfig {
            mode: Some(GatewayTlsMode::Terminate),
            certificate_refs: None,
            options: None,
            resolved_certificate_refs: None,
            frontend_validation: Some(FrontendTLSValidation {
                ca_certificate_refs: ca_refs,
                mode: None,
            }),
            resolved_frontend_ca_refs: None,
            frontend_matcher_eligibility: None,
        }),
        allowed_routes: None,
    }
}

#[test]
fn gateway_service_lookup_prefers_shared_service_over_unrelated_same_named_service() {
    let candidates = gateway_service_lookup_candidates("gateway-conformance-infra", "same-namespace");

    assert_eq!(
        candidates,
        vec![
            ("edgion-system".to_string(), GATEWAY_NAME.to_string()),
            ("gateway-conformance-infra".to_string(), "same-namespace".to_string()),
        ]
    );
}

#[test]
fn gateway_service_lookup_avoids_duplicate_fixed_service_candidate() {
    let candidates = gateway_service_lookup_candidates("edgion-system", GATEWAY_NAME);

    assert_eq!(
        candidates,
        vec![("edgion-system".to_string(), GATEWAY_NAME.to_string())]
    );
}

#[test]
fn gateway_service_address_uses_assigned_load_balancer_ingress() {
    let service: k8s_openapi::api::core::v1::Service = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge", "namespace": "demo"},
        "spec": {"type": "LoadBalancer", "clusterIP": "10.96.0.20"},
        "status": {"loadBalancer": {"ingress": [{"hostname": "edge.example.com"}]}}
    }))
    .unwrap();
    let addresses = assigned_service_addresses(&service);
    let address = &addresses[0];
    assert_eq!(address.address_type.as_deref(), Some("Hostname"));
    assert_eq!(address.value, "edge.example.com");

    let mut pending = service;
    pending.status = None;
    assert!(assigned_service_addresses(&pending).is_empty());
}

#[test]
fn dedicated_gateway_accepts_all_assigned_load_balancer_ingresses() {
    let service: k8s_openapi::api::core::v1::Service = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge", "namespace": "demo"},
        "spec": {"type": "LoadBalancer", "clusterIP": "10.96.0.20"},
        "status": {"loadBalancer": {"ingress": [
            {"ip": "192.0.2.10"}, {"ip": "192.0.2.11"},
            {"ip": "2001:0db8::1"}, {"hostname": "edge.example.com"}
        ]}}
    }))
    .unwrap();
    let assigned = assigned_service_addresses(&service);
    assert_eq!(assigned.len(), 4);

    let gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge", "namespace": "demo"},
        "spec": {"gatewayClassName": "test", "addresses": [
            {"type": "IPAddress", "value": "192.0.2.11"},
            {"type": "IPAddress", "value": "2001:db8::1"},
            {"type": "Hostname", "value": "edge.example.com"}
        ], "listeners": []}
    }))
    .unwrap();
    assert!(requested_addresses_match_assigned(&gateway, &assigned));
    assert!(matches!(
        classify_dedicated_addresses(&gateway, assigned),
        DedicatedAddressState::Assigned(addresses) if addresses.len() == 4
    ));
    assert!(matches!(
        classify_dedicated_addresses(&gateway, Vec::new()),
        DedicatedAddressState::Pending
    ));
}

#[test]
fn dedicated_gateway_service_name_matches_provisioner() {
    assert_eq!(
        dedicated_gateway_service_name(
            "gateway-conformance-infra/same-namespace",
            "e78e966c-29ec-4827-8a1d-a4c3b07d1169"
        ),
        "edgion-gw-ffb7d8f091282df4"
    );
}

#[test]
fn dedicated_gateway_without_service_does_not_advertise_shared_address() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, Arc::clone(&runtime));
    let handler = GatewayHandler::new(None, None);
    let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {
            "name": "edge", "namespace": "demo", "uid": "uid-1",
            "annotations": {"edgion.io/dedicated-gateway-instance": "true"}
        },
        "spec": {
            "gatewayClassName": "test",
            "listeners": [{"name": "http", "port": 80, "protocol": "HTTP"}]
        }
    }))
    .unwrap();
    assert!(derive_gateway_addresses(&gateway, None, &runtime).is_empty());
    handler.update_status(&mut gateway, &ctx, &[]);
    let status = gateway.status.unwrap();
    assert!(status.addresses.unwrap().is_empty());
    assert!(status.conditions.unwrap().iter().any(|condition| {
        condition.type_ == "Programmed" && condition.status == "False" && condition.reason == "AddressNotAssigned"
    }));
}

#[test]
fn dedicated_gateway_requested_address_must_match_service_assignment() {
    let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge", "namespace": "demo"},
        "spec": {"gatewayClassName": "test", "addresses": [{"type": "IPAddress", "value": "192.0.2.10"}], "listeners": []}
    })).unwrap();
    let assigned = edgion_resources::resources::gateway::GatewayStatusAddress {
        address_type: Some("IPAddress".into()),
        value: "192.0.2.11".into(),
    };
    assert!(!requested_addresses_match_assigned(
        &gateway,
        std::slice::from_ref(&assigned)
    ));
    assert!(matches!(
        classify_dedicated_addresses(&gateway, vec![assigned.clone()]),
        DedicatedAddressState::Unusable(addresses) if addresses.len() == 1
    ));
    gateway.spec.addresses = None;
    assert!(requested_addresses_match_assigned(&gateway, &[assigned]));
}

#[test]
fn has_all_ca_refs_invalid_returns_false_when_no_refs_configured() {
    let listener = listener_with_ca_refs(vec![]);
    assert!(!has_all_ca_refs_invalid(&listener, "gw-ns"));
}

#[test]
fn has_all_ca_refs_invalid_uses_each_declared_index_including_duplicates() {
    let mut listener = listener_with_ca_refs(vec![("ns-a", "same"), ("ns-a", "same")]);
    listener.tls.as_mut().unwrap().resolved_frontend_ca_refs = Some(vec![
        ResolvedFrontendCAReference {
            index: 0,
            source: FrontendCASourceIdentity {
                kind: FrontendCASourceKind::Secret,
                namespace: "ns-a".to_string(),
                name: "same".to_string(),
            },
            ca_certificate: None,
            error: Some(FrontendCAResolutionError::NotFound),
        },
        ResolvedFrontendCAReference {
            index: 1,
            source: FrontendCASourceIdentity {
                kind: FrontendCASourceKind::Secret,
                namespace: "ns-a".to_string(),
                name: "same".to_string(),
            },
            ca_certificate: None,
            error: Some(FrontendCAResolutionError::NotFound),
        },
    ]);
    assert!(has_all_ca_refs_invalid(&listener, "gw-ns"));
}

#[test]
fn has_all_ca_refs_invalid_is_false_when_one_index_is_valid() {
    let mut listener = listener_with_ca_refs(vec![("ns-a", "ref-a"), ("ns-b", "ref-b")]);
    listener.tls.as_mut().unwrap().resolved_frontend_ca_refs = Some(vec![
        ResolvedFrontendCAReference {
            index: 0,
            source: FrontendCASourceIdentity {
                kind: FrontendCASourceKind::Secret,
                namespace: "ns-a".to_string(),
                name: "ref-a".to_string(),
            },
            ca_certificate: None,
            error: Some(FrontendCAResolutionError::NotFound),
        },
        ResolvedFrontendCAReference {
            index: 1,
            source: FrontendCASourceIdentity {
                kind: FrontendCASourceKind::Secret,
                namespace: "ns-b".to_string(),
                name: "ref-b".to_string(),
            },
            ca_certificate: Some(ByteString(b"certificate".to_vec())),
            error: None,
        },
    ]);
    assert!(!has_all_ca_refs_invalid(&listener, "gw-ns"));
}

#[test]
fn frontend_ca_status_distinguishes_partial_from_fully_invalid_pem_sets() {
    let runtime = ControllerRuntime::default();
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["client.example.com".to_string()]).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let valid_pem = params.self_signed(&key).unwrap().pem();
    let make_secret = |name: &str, pem: &[u8]| Secret {
        metadata: kube::api::ObjectMeta {
            namespace: Some("gw-ns".to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        data: Some(BTreeMap::from([("ca.crt".to_string(), ByteString(pem.to_vec()))])),
        ..Default::default()
    };
    runtime.secret_store.update(
        HashMap::from([
            ("gw-ns/valid".to_string(), make_secret("valid", valid_pem.as_bytes())),
            (
                "gw-ns/garbage".to_string(),
                make_secret("garbage", b"not a certificate"),
            ),
        ]),
        &HashSet::new(),
    );
    let mut gateway = make_test_gateway("gw-ns");
    gateway.metadata.name = Some("gateway".to_string());

    let mut partial = listener_with_ca_refs(vec![("gw-ns", "valid"), ("gw-ns", "garbage")]);
    partial.tls.as_mut().unwrap().resolved_frontend_ca_refs = Some(vec![
        ResolvedFrontendCAReference {
            index: 0,
            source: FrontendCASourceIdentity {
                kind: FrontendCASourceKind::Secret,
                namespace: "gw-ns".to_string(),
                name: "valid".to_string(),
            },
            ca_certificate: Some(ByteString(valid_pem.as_bytes().to_vec())),
            error: None,
        },
        ResolvedFrontendCAReference {
            index: 1,
            source: FrontendCASourceIdentity {
                kind: FrontendCASourceKind::Secret,
                namespace: "gw-ns".to_string(),
                name: "garbage".to_string(),
            },
            ca_certificate: None,
            error: Some(FrontendCAResolutionError::InvalidCertificate),
        },
    ]);
    let partial_errors = validate_listener_resolved_refs(&gateway, &partial, &runtime);
    assert!(!partial_errors.is_empty());
    assert!(!has_all_ca_refs_invalid(&partial, "gw-ns"));

    let mut full = listener_with_ca_refs(vec![("gw-ns", "garbage")]);
    full.tls.as_mut().unwrap().resolved_frontend_ca_refs = Some(vec![ResolvedFrontendCAReference {
        index: 0,
        source: FrontendCASourceIdentity {
            kind: FrontendCASourceKind::Secret,
            namespace: "gw-ns".to_string(),
            name: "garbage".to_string(),
        },
        ca_certificate: None,
        error: Some(FrontendCAResolutionError::InvalidCertificate),
    }]);
    let _full_errors = validate_listener_resolved_refs(&gateway, &full, &runtime);
    assert!(has_all_ca_refs_invalid(&full, "gw-ns"));
}

#[test]
fn insecure_frontend_missing_ca_does_not_create_status_error() {
    let runtime = ControllerRuntime::default();
    let gateway = make_test_gateway("gw-ns");
    let mut listener = listener_with_ca_refs(vec![("gw-ns", "missing")]);
    let tls = listener.tls.as_mut().unwrap();
    tls.frontend_validation.as_mut().unwrap().mode = Some(FrontendValidationMode::AllowInsecureFallback);
    tls.resolved_frontend_ca_refs = Some(vec![ResolvedFrontendCAReference {
        index: 0,
        source: FrontendCASourceIdentity {
            kind: FrontendCASourceKind::Secret,
            namespace: "gw-ns".to_string(),
            name: "missing".to_string(),
        },
        ca_certificate: None,
        error: Some(FrontendCAResolutionError::NotFound),
    }]);
    assert!(validate_listener_resolved_refs(&gateway, &listener, &runtime).is_empty());
    assert!(!has_all_ca_refs_invalid(&listener, "gw-ns"));
}

#[test]
fn frontend_without_serving_refs_requires_exact_edgion_tls_opt_in() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);

    for (provider, expected) in [
        (None, FrontendMatcherEligibility::StrictReject),
        (Some("edgiontls"), FrontendMatcherEligibility::StrictReject),
        (
            Some("EdgionTls"),
            FrontendMatcherEligibility::RequireExactEdgionTlsCertificate,
        ),
    ] {
        let mut gateway = make_test_gateway("gw-ns");
        gateway.metadata.name = Some("gateway".to_string());
        let mut listener = listener_with_ca_refs(vec![("gw-ns", "missing")]);
        let tls = listener.tls.as_mut().unwrap();
        tls.frontend_validation.as_mut().unwrap().mode = Some(FrontendValidationMode::AllowInsecureFallback);
        tls.certificate_refs = None;
        tls.options = provider.map(|value| serde_json::json!({"edgion.io/cert-provider": value}));
        tls.resolved_frontend_ca_refs = Some(vec![ResolvedFrontendCAReference {
            index: 0,
            source: FrontendCASourceIdentity {
                kind: FrontendCASourceKind::Secret,
                namespace: "gw-ns".to_string(),
                name: "missing".to_string(),
            },
            ca_certificate: None,
            error: Some(FrontendCAResolutionError::NotFound),
        }]);
        gateway.spec.listeners = Some(vec![listener]);

        handler.update_status(&mut gateway, &ctx, &[]);
        assert_eq!(
            gateway.spec.listeners.as_ref().unwrap()[0]
                .tls
                .as_ref()
                .unwrap()
                .frontend_matcher_eligibility,
            Some(expected),
            "provider={provider:?}"
        );
    }
}

#[tokio::test]
async fn real_serving_certificate_and_private_key_are_resolved_and_validated() {
    let runtime = Arc::new(ControllerRuntime::default());
    let key = rcgen::KeyPair::generate().unwrap();
    let params = rcgen::CertificateParams::new(vec!["server.example.com".to_string()]).unwrap();
    let cert = params.self_signed(&key).unwrap().pem();
    let secret = Secret {
        metadata: kube::api::ObjectMeta {
            namespace: Some("gw-ns".to_string()),
            name: Some("server".to_string()),
            ..Default::default()
        },
        data: Some(BTreeMap::from([
            ("tls.crt".to_string(), ByteString(cert.into_bytes())),
            ("tls.key".to_string(), ByteString(key.serialize_pem().into_bytes())),
        ])),
        ..Default::default()
    };
    runtime
        .secret_store
        .update(HashMap::from([("gw-ns/server".to_string(), secret)]), &HashSet::new());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let mut gateway = make_test_gateway("gw-ns");
    gateway.metadata.name = Some("gateway".to_string());
    gateway.spec.listeners = Some(vec![GatewayListener {
        name: "https".to_string(),
        hostname: Some("server.example.com".to_string()),
        port: 443,
        protocol: "HTTPS".to_string(),
        tls: Some(GatewayTLSConfig {
            mode: Some(GatewayTlsMode::Terminate),
            certificate_refs: Some(vec![SecretObjectReference {
                group: None,
                kind: None,
                namespace: None,
                name: "server".to_string(),
            }]),
            options: None,
            resolved_certificate_refs: None,
            frontend_validation: None,
            resolved_frontend_ca_refs: None,
            frontend_matcher_eligibility: None,
        }),
        allowed_routes: None,
    }]);

    let handler = GatewayHandler::new(None, None);
    let parsed = match handler.parse(gateway, &ctx).await {
        ProcessResult::Continue(gateway) => gateway,
        ProcessResult::Skip { reason } => panic!("unexpected Skip: {reason}"),
    };
    let listener = &parsed.spec.listeners.as_ref().unwrap()[0];
    assert!(validate_listener_resolved_refs(&parsed, listener, &runtime).is_empty());
    let outcome = &listener
        .tls
        .as_ref()
        .unwrap()
        .resolved_certificate_refs
        .as_ref()
        .unwrap()[0];
    let payload = outcome.secret.as_ref().expect("real server Secret must resolve");
    assert_eq!(payload.metadata.name.as_deref(), Some("server"));
    assert_eq!(payload.metadata.namespace.as_deref(), Some("gw-ns"));
}

/// Reject foreign slots without losing either form of local dependency.
#[tokio::test]
async fn gateway_plugin_annotation_registers_refs() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());

    let mut gw = make_test_gateway("gw-ns");
    gw.metadata.name = Some("my-gateway".to_string());
    let mut annotations = BTreeMap::new();
    annotations.insert(
        "edgion.io/edgion-plugins".to_string(),
        "gw-ns/p1, ns1/p1, p2".to_string(),
    );
    gw.metadata.annotations = Some(annotations);

    let handler = GatewayHandler::new(None, None);
    handler.parse(gw.clone(), &ctx).await;
    let error = gateway_plugin_ref_errors(&gw, &runtime).join("; ");
    assert!(error.contains("invalid reference namespace"));
    assert!(!error.contains("not found: ns1/p1"));
    assert!(runtime.plugin_ref_mgr.get_refs("ns1/p1").is_empty());
    let refs_p1 = runtime.plugin_ref_mgr.get_refs("gw-ns/p1");
    assert_eq!(refs_p1.len(), 1);
    assert_eq!(refs_p1[0].resource_key(), "gw-ns/my-gateway");

    // "p2" (bare name) must be expanded with the Gateway's namespace "gw-ns".
    let refs_p2 = runtime.plugin_ref_mgr.get_refs("gw-ns/p2");
    assert_eq!(refs_p2.len(), 1, "expected one Gateway ref for gw-ns/p2");
    assert_eq!(refs_p2[0].resource_key(), "gw-ns/my-gateway");
}

#[tokio::test]
async fn gateway_backend_client_certificate_is_resolved_and_registered() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());

    let mut secret = Secret::default();
    secret.metadata.namespace = Some("gw-ns".to_string());
    secret.metadata.name = Some("client-cert".to_string());
    secret.data = Some(BTreeMap::from([
        ("tls.crt".to_string(), ByteString(b"certificate".to_vec())),
        ("tls.key".to_string(), ByteString(b"private-key".to_vec())),
    ]));
    runtime.secret_store.update(
        HashMap::from([("gw-ns/client-cert".to_string(), secret)]),
        &HashSet::new(),
    );

    let mut gw = make_test_gateway("gw-ns");
    gw.metadata.name = Some("my-gateway".to_string());
    gw.spec.tls = Some(GatewaySpecTLS {
        backend: Some(GatewayBackendTLS {
            resolved_client_certificate_error: None,
            client_certificate_ref: Some(SecretObjectReference {
                group: None,
                kind: None,
                name: "client-cert".to_string(),
                namespace: None,
            }),
            resolved_client_certificate: None,
        }),
        frontend: None,
    });

    let handler = GatewayHandler::new(None, None);
    let ProcessResult::Continue(parsed) = handler.parse(gw, &ctx).await else {
        panic!("Gateway parse unexpectedly skipped the resource");
    };

    assert!(
        parsed
            .spec
            .tls
            .and_then(|tls| tls.backend)
            .and_then(|backend| backend.resolved_client_certificate)
            .is_some(),
        "Gateway backend client certificate must be embedded for conf_sync"
    );
    let refs = runtime.secret_ref_manager.get_refs("gw-ns/client-cert");
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].resource_key(), "gw-ns/my-gateway");
}

fn frontend_validation(kind: &str, name: &str, mode: Option<FrontendValidationMode>) -> FrontendTLSValidation {
    FrontendTLSValidation {
        ca_certificate_refs: vec![FrontendCACertificateRef {
            group: String::new(),
            kind: kind.to_string(),
            name: name.to_string(),
            namespace: None,
        }],
        mode,
    }
}

#[tokio::test]
async fn standard_frontend_projection_is_https_only_authoritative_and_resolves_all_kinds() {
    let runtime = Arc::new(ControllerRuntime::default());
    runtime.secret_store.update(
        HashMap::from([(
            "gw-ns/default-ca".to_string(),
            Secret {
                metadata: kube::api::ObjectMeta {
                    namespace: Some("gw-ns".to_string()),
                    name: Some("default-ca".to_string()),
                    ..Default::default()
                },
                data: Some(BTreeMap::from([(
                    "ca.crt".to_string(),
                    ByteString(b"secret-ca".to_vec()),
                )])),
                ..Default::default()
            },
        )]),
        &HashSet::new(),
    );
    runtime.configmap_store.update(
        HashMap::from([(
            "gw-ns/port-ca".to_string(),
            ConfigMap {
                metadata: kube::api::ObjectMeta {
                    namespace: Some("gw-ns".to_string()),
                    name: Some("port-ca".to_string()),
                    ..Default::default()
                },
                data: Some(BTreeMap::from([("ca.crt".to_string(), "configmap-ca".to_string())])),
                ..Default::default()
            },
        )]),
        &HashSet::new(),
    );
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let raw = frontend_validation("Secret", "raw-ca", None);
    let mut gateway = make_test_gateway("gw-ns");
    gateway.metadata.name = Some("gateway".to_string());
    gateway.spec.tls = Some(GatewaySpecTLS {
        backend: None,
        frontend: Some(GatewayFrontendTLS {
            default: GatewayFrontendTLSDefault {
                validation: Some(frontend_validation("Secret", "default-ca", None)),
            },
            per_port: Some(vec![GatewayFrontendTLSPerPort {
                port: 8443,
                tls: GatewayFrontendTLSDefault {
                    validation: Some(frontend_validation(
                        "ConfigMap",
                        "port-ca",
                        Some(FrontendValidationMode::AllowInsecureFallback),
                    )),
                },
            }]),
        }),
    });
    gateway.spec.listeners = Some(vec![
        GatewayListener {
            name: "https-default".to_string(),
            hostname: None,
            port: 443,
            protocol: "HTTPS".to_string(),
            tls: Some(GatewayTLSConfig {
                mode: Some(GatewayTlsMode::Terminate),
                certificate_refs: None,
                options: None,
                resolved_certificate_refs: None,
                frontend_validation: Some(raw.clone()),
                resolved_frontend_ca_refs: None,
                frontend_matcher_eligibility: None,
            }),
            allowed_routes: None,
        },
        GatewayListener {
            name: "https-port".to_string(),
            hostname: None,
            port: 8443,
            protocol: "HTTPS".to_string(),
            tls: None,
            allowed_routes: None,
        },
        GatewayListener {
            name: "tls-ignored".to_string(),
            hostname: None,
            port: 9443,
            protocol: "TLS".to_string(),
            tls: Some(GatewayTLSConfig {
                mode: Some(GatewayTlsMode::Terminate),
                certificate_refs: None,
                options: None,
                resolved_certificate_refs: None,
                frontend_validation: Some(raw),
                resolved_frontend_ca_refs: None,
                frontend_matcher_eligibility: None,
            }),
            allowed_routes: None,
        },
    ]);

    let ProcessResult::Continue(parsed) = GatewayHandler::new(None, None).parse(gateway, &ctx).await else {
        panic!("parse skipped");
    };
    let listeners = parsed.spec.listeners.unwrap();
    let default_tls = listeners[0].tls.as_ref().unwrap();
    assert_eq!(
        default_tls.frontend_validation.as_ref().unwrap().ca_certificate_refs[0].name,
        "default-ca"
    );
    assert_eq!(default_tls.resolved_frontend_ca_refs.as_ref().unwrap().len(), 1);
    let port_tls = listeners[1].tls.as_ref().unwrap();
    assert_eq!(
        port_tls.frontend_validation.as_ref().unwrap().ca_certificate_refs[0].name,
        "port-ca"
    );
    assert_eq!(port_tls.resolved_frontend_ca_refs.as_ref().unwrap().len(), 1);
    assert!(listeners[2].tls.as_ref().unwrap().frontend_validation.is_none());
    assert!(listeners[2].tls.as_ref().unwrap().resolved_frontend_ca_refs.is_none());
    assert_eq!(
        runtime
            .frontend_ca_ref_manager
            .get_refs(&FrontendCaSourceKey::new(FrontendCaSourceKind::Secret, "gw-ns", "default-ca").index_key())
            .len(),
        1
    );
    assert_eq!(
        runtime
            .frontend_ca_ref_manager
            .get_refs(&FrontendCaSourceKey::new(FrontendCaSourceKind::ConfigMap, "gw-ns", "port-ca").index_key())
            .len(),
        1
    );
}

#[tokio::test]
async fn frontend_projects_sixteen_ca_references_in_fallback_mode() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let mut gateway = make_test_gateway("gw-ns");
    gateway.metadata.name = Some("gateway".to_string());
    let mut validation = frontend_validation("ConfigMap", "ca-0", Some(FrontendValidationMode::AllowInsecureFallback));
    validation.ca_certificate_refs = (0..16)
        .map(|index| FrontendCACertificateRef {
            group: String::new(),
            kind: "ConfigMap".to_string(),
            name: format!("ca-{index}"),
            namespace: None,
        })
        .collect();
    gateway.spec.tls = Some(GatewaySpecTLS {
        backend: None,
        frontend: Some(GatewayFrontendTLS {
            default: GatewayFrontendTLSDefault {
                validation: Some(validation),
            },
            per_port: None,
        }),
    });
    gateway.spec.listeners = Some(vec![GatewayListener {
        name: "https".to_string(),
        hostname: None,
        port: 443,
        protocol: "HTTPS".to_string(),
        tls: Some(GatewayTLSConfig {
            mode: Some(GatewayTlsMode::Terminate),
            certificate_refs: None,
            options: None,
            resolved_certificate_refs: None,
            frontend_validation: None,
            resolved_frontend_ca_refs: None,
            frontend_matcher_eligibility: None,
        }),
        allowed_routes: None,
    }]);

    let ProcessResult::Continue(parsed) = GatewayHandler::new(None, None).parse(gateway, &ctx).await else {
        panic!("gateway parse unexpectedly stopped");
    };
    let listeners = parsed.spec.listeners.as_ref().unwrap();
    let tls = listeners[0].tls.as_ref().unwrap();
    assert_eq!(tls.frontend_validation.as_ref().unwrap().ca_certificate_refs.len(), 16);
    assert_eq!(tls.resolved_frontend_ca_refs.as_ref().unwrap().len(), 16);
    assert_ne!(
        tls.frontend_matcher_eligibility,
        Some(FrontendMatcherEligibility::StrictReject)
    );
}

#[tokio::test]
async fn per_port_empty_tls_explicitly_disables_default_without_fallback() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let mut gateway = make_test_gateway("gw-ns");
    gateway.spec.tls = Some(GatewaySpecTLS {
        backend: None,
        frontend: Some(GatewayFrontendTLS {
            default: GatewayFrontendTLSDefault {
                validation: Some(frontend_validation("Secret", "default-ca", None)),
            },
            per_port: Some(vec![GatewayFrontendTLSPerPort {
                port: 443,
                tls: GatewayFrontendTLSDefault { validation: None },
            }]),
        }),
    });
    gateway.spec.listeners = Some(vec![GatewayListener {
        name: "https".to_string(),
        hostname: None,
        port: 443,
        protocol: "HTTPS".to_string(),
        tls: Some(GatewayTLSConfig {
            mode: Some(GatewayTlsMode::Terminate),
            certificate_refs: None,
            options: None,
            resolved_certificate_refs: None,
            frontend_validation: Some(frontend_validation("Secret", "forged", None)),
            resolved_frontend_ca_refs: None,
            frontend_matcher_eligibility: None,
        }),
        allowed_routes: None,
    }]);

    let ProcessResult::Continue(parsed) = GatewayHandler::new(None, None).parse(gateway, &ctx).await else {
        panic!("gateway parse unexpectedly stopped")
    };
    let tls = parsed.spec.listeners.unwrap()[0].tls.as_ref().unwrap().clone();
    assert!(tls.frontend_validation.is_none());
    assert!(tls.resolved_frontend_ca_refs.is_none());
}

#[test]
fn frontend_runtime_validation_rejects_duplicate_range_and_nonempty_group() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let mut gateway = make_test_gateway("gw-ns");
    let invalid = FrontendTLSValidation {
        ca_certificate_refs: vec![FrontendCACertificateRef {
            group: "core".to_string(),
            kind: "Secret".to_string(),
            name: "ca".to_string(),
            namespace: None,
        }],
        mode: None,
    };
    gateway.spec.tls = Some(GatewaySpecTLS {
        backend: None,
        frontend: Some(GatewayFrontendTLS {
            default: GatewayFrontendTLSDefault {
                validation: Some(invalid),
            },
            per_port: Some(vec![
                GatewayFrontendTLSPerPort {
                    port: 0,
                    tls: GatewayFrontendTLSDefault { validation: None },
                },
                GatewayFrontendTLSPerPort {
                    port: 0,
                    tls: GatewayFrontendTLSDefault { validation: None },
                },
            ]),
        }),
    });
    let errors = GatewayHandler::new(None, None).validate(&gateway, &ctx);
    assert!(errors.iter().any(|error| error.contains("outside 1..=65535")));
    assert!(errors.iter().any(|error| error.contains("duplicate port")));
    assert!(errors.iter().any(|error| error.contains("exact empty core group")));
}

#[test]
fn frontend_namespace_validation_accepts_internal_consecutive_hyphens() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let mut gateway = make_test_gateway("gw-ns");
    gateway.spec.tls = Some(GatewaySpecTLS {
        backend: None,
        frontend: Some(GatewayFrontendTLS {
            default: GatewayFrontendTLSDefault {
                validation: Some(FrontendTLSValidation {
                    ca_certificate_refs: vec![FrontendCACertificateRef {
                        group: String::new(),
                        kind: "Secret".to_string(),
                        name: "ca".to_string(),
                        namespace: Some("team--trust".to_string()),
                    }],
                    mode: None,
                }),
            },
            per_port: None,
        }),
    });
    assert!(GatewayHandler::new(None, None).validate(&gateway, &ctx).is_empty());
}

#[tokio::test]
async fn oversized_raw_listener_vector_is_revoked_before_traversal() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);
    let mut gateway = make_test_gateway("gw-ns");
    gateway.metadata.name = Some("oversized".to_string());
    gateway.spec.listeners = Some(
        (0..=edgion_resources::resources::gateway::MAX_GATEWAY_LISTENERS)
            .map(|index| GatewayListener {
                name: format!("listener-{index}"),
                hostname: None,
                port: 10_000 + index as i32,
                protocol: "HTTPS".to_string(),
                tls: None,
                allowed_routes: None,
            })
            .collect(),
    );
    let errors = handler.validate(&gateway, &ctx);
    assert_eq!(errors.len(), 1);
    let parsed = match handler.parse(gateway, &ctx).await {
        ProcessResult::Continue(parsed) => parsed,
        ProcessResult::Skip { reason } => panic!("unexpected skip: {reason}"),
    };
    assert!(
        parsed.spec.listeners.is_none(),
        "invalid update must revoke old listeners"
    );
}

#[tokio::test]
async fn attachment_dependency_barrier_covers_publish_unpublish_and_same_key_recreate() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::edgion_tls::EdgionTlsHandler;

    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let gateway_handler = Arc::new(GatewayHandler::new(None, None));
    let gateway_processor = Arc::new(ResourceProcessor::<Gateway>::new(
        ResourceKind::Gateway.as_str(),
        16,
        gateway_handler.clone(),
        runtime.clone(),
    ));
    let tls_handler = Arc::new(EdgionTlsHandler::default());
    let tls_processor = Arc::new(ResourceProcessor::<EdgionTls>::new(
        ResourceKind::EdgionTls.as_str(),
        16,
        tls_handler.clone(),
        runtime.clone(),
    ));
    runtime.processor_registry.register(gateway_processor.clone());
    runtime.processor_registry.register(tls_processor.clone());

    let mut gateway = make_test_gateway("test-ns");
    gateway.metadata.name = Some("gateway".to_string());
    gateway.metadata.uid = Some("uid-1".to_string());
    gateway.metadata.generation = Some(1);
    gateway.spec.listeners = Some(vec![GatewayListener {
        name: "https".to_string(),
        hostname: Some("example.com".to_string()),
        port: 443,
        protocol: "HTTPS".to_string(),
        tls: None,
        allowed_routes: None,
    }]);
    let raw = Arc::new(crate::conf_mgr::sync_runtime::resource_processor::LocalRawStore::new());
    raw.upsert("test-ns/gateway".into(), Arc::new(gateway.clone()));
    gateway_processor.set_raw_store(raw);

    let tls = EdgionTls {
        metadata: kube::core::ObjectMeta {
            name: Some("tls".to_string()),
            namespace: Some("test-ns".to_string()),
            ..Default::default()
        },
        spec: EdgionTlsSpec {
            current_status: None,
            parent_refs: Some(vec![ParentReference {
                group: None,
                kind: None,
                namespace: None,
                name: "gateway".to_string(),
                section_name: Some("https".to_string()),
                port: None,
            }]),
            hosts: vec!["example.com".to_string()],
            secret_ref: SecretObjectReference {
                group: None,
                kind: None,
                namespace: None,
                name: "missing".to_string(),
            },
            client_auth: None,
            min_tls_version: None,
            ciphers: None,
            secret: None,
            resolved_listeners: None,
            resolved_listener_attachments: None,
            resolved_log_labels: None,
        },
        status: None,
    };

    // Register against the raw Gateway before it has been published.
    let ProcessResult::Continue(unpublished) = tls_handler.parse(tls.clone(), &ctx).await else {
        panic!("unpublished parent must leave EdgionTls unbound");
    };
    assert!(unpublished.spec.resolved_listener_attachments.is_none());

    gateway_processor.save(gateway.clone(), None);
    gateway_handler.after_publish(&gateway, &ctx).await;
    let queued = tokio::time::timeout(std::time::Duration::from_secs(1), tls_processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queued.key, "test-ns/tls");
    tls_processor.workqueue().done(&queued.key);

    let ProcessResult::Continue(parsed) = tls_handler.parse(tls.clone(), &ctx).await else {
        panic!("published parent must resolve");
    };
    let first = parsed.spec.resolved_listener_attachments.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].attachment.listener_name, "https");
    assert_eq!(first[0].attachment.listener_key.as_ref(), "0.0.0.0:443/HTTPS");

    let delayed = &tls_processor.workqueue().metrics().delayed_total;
    let scheduled = delayed.load(std::sync::atomic::Ordering::Relaxed);
    gateway.metadata.generation = Some(2);
    gateway_processor.save(gateway.clone(), None);
    gateway_handler.after_publish(&gateway, &ctx).await;
    assert!(tls_processor.workqueue().is_empty());
    assert_eq!(delayed.load(std::sync::atomic::Ordering::Relaxed), scheduled);

    gateway_processor.remove("test-ns/gateway", None);
    gateway_handler.after_unpublish(&gateway, &ctx).await;
    let deleted = tokio::time::timeout(std::time::Duration::from_secs(1), tls_processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deleted.key, "test-ns/tls");
    tls_processor.workqueue().done(&deleted.key);

    let ProcessResult::Continue(withdrawn) = tls_handler.parse(tls.clone(), &ctx).await else {
        panic!("withdrawn parent must leave EdgionTls unbound");
    };
    assert!(withdrawn.spec.resolved_listener_attachments.is_none());

    gateway.metadata.uid = Some("uid-2".into());
    gateway_processor.save(gateway.clone(), None);
    gateway_handler.after_publish(&gateway, &ctx).await;
    let recreated = tokio::time::timeout(std::time::Duration::from_secs(1), tls_processor.workqueue().dequeue())
        .await
        .unwrap()
        .unwrap();
    tls_processor.workqueue().done(&recreated.key);

    let reparsed = match tls_handler.parse(tls, &ctx).await {
        ProcessResult::Continue(parsed) => parsed,
        ProcessResult::Skip { reason } => panic!("unexpected skip: {reason}"),
    };
    assert_eq!(reparsed.spec.resolved_listener_attachments.unwrap(), first);
}

fn make_gateway_with_plugin_annotation(ns: &str, annotation_value: &str) -> Gateway {
    let mut gw = make_test_gateway(ns);
    gw.metadata.name = Some("plugin-gateway".into());
    let mut annotations = BTreeMap::new();
    annotations.insert("edgion.io/edgion-plugins".to_string(), annotation_value.to_string());
    gw.metadata.annotations = Some(annotations);
    gw
}

#[test]
fn gateway_resolved_refs_message_deduplicates_invalid_namespaces() {
    let refs = (0..320).map(|i| format!("other/p{i}")).collect::<Vec<_>>().join(",");
    let mut gateway = make_gateway_with_plugin_annotation("apps", &refs);
    let ctx = proxy_protocol_test_context(Arc::new(ControllerRuntime::default()));
    GatewayHandler::new(None, None).update_status(&mut gateway, &ctx, &[]);
    let conditions = gateway.status.unwrap().conditions.unwrap();
    let resolved = conditions.iter().find(|c| c.type_ == "ResolvedRefs").unwrap();
    assert_eq!(resolved.status, "False");
    assert_eq!(resolved.reason, "InvalidPluginsRef");
    assert_eq!(
        resolved.message,
        "EdgionPlugins reference: invalid reference namespace. Use a valid plugin name in the Gateway namespace"
    );
}

#[test]
fn gateway_resolved_refs_message_bounds_merged_diagnostics() {
    use edgion_resources::resources::gateway::ClientCertificateResolutionError;

    let names = (0..500).map(|i| format!("p{i:050}")).collect::<Vec<_>>();
    let mut gateway = make_gateway_with_plugin_annotation("apps", &names.join(","));
    gateway.spec.tls = Some(GatewaySpecTLS {
        backend: Some(GatewayBackendTLS {
            client_certificate_ref: Some(SecretObjectReference {
                group: None,
                kind: None,
                name: "client".into(),
                namespace: Some("certs".into()),
            }),
            resolved_client_certificate: None,
            resolved_client_certificate_error: Some(ClientCertificateResolutionError::RefNotPermitted),
        }),
        frontend: None,
    });
    let ctx = proxy_protocol_test_context(Arc::new(ControllerRuntime::default()));
    GatewayHandler::new(None, None).update_status(&mut gateway, &ctx, &[]);
    let conditions = gateway.status.unwrap().conditions.unwrap();
    let resolved = conditions.iter().find(|c| c.type_ == "ResolvedRefs").unwrap();
    assert_eq!(resolved.status, "False");
    assert_eq!(resolved.reason, "RefNotPermitted");
    assert!(resolved.message.chars().count() <= 32_768);
    let (details, summary) = resolved.message.rsplit_once("; ").unwrap();
    let (certificate, plugins) = details.split_once("; ").unwrap();
    assert!(certificate.contains("certs/client"));
    let kept = plugins.split("; ").count();
    assert!((1..names.len()).contains(&kept));
    assert_eq!(summary, format!("omitted diagnostics: {}", names.len() - kept));
    for (part, name) in plugins.split("; ").zip(names) {
        assert_eq!(part, format!("EdgionPlugins not found: apps/{name}"));
    }
}

#[test]
fn validate_plugin_ref_no_annotation_returns_none() {
    let runtime = ControllerRuntime::default();
    let gw = make_test_gateway("default");
    assert!(gateway_plugin_ref_errors(&gw, &runtime).is_empty());
}

#[test]
fn validate_plugin_ref_empty_annotation_returns_none() {
    let runtime = ControllerRuntime::default();
    let gw = make_gateway_with_plugin_annotation("default", "  ");
    assert!(gateway_plugin_ref_errors(&gw, &runtime).is_empty());
}

#[test]
fn validate_plugin_ref_missing_resource_returns_error() {
    let runtime = ControllerRuntime::default();
    // "default/my-plugin" does not exist in the (empty) registry.
    let gw = make_gateway_with_plugin_annotation("default", "default/my-plugin");
    let result = gateway_plugin_ref_errors(&gw, &runtime);
    assert_eq!(result, ["EdgionPlugins not found: default/my-plugin"]);
}

#[test]
fn validate_plugin_ref_fallback_to_gateway_ns() {
    let runtime = ControllerRuntime::default();
    // Bare name "my-plugin" should be expanded to "my-ns/my-plugin".
    let gw = make_gateway_with_plugin_annotation("my-ns", "my-plugin");
    let result = gateway_plugin_ref_errors(&gw, &runtime);
    assert_eq!(result, ["EdgionPlugins not found: my-ns/my-plugin"]);
}

#[test]
fn proxy_protocol_unsupported_extension_invalidates_previous_trust_and_recovers() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime.clone());
    let gateway = make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"policy"}}"#);
    let resource_ref = ResourceRef::new(ResourceKind::Gateway, Some("default".into()), "gateway".into());
    for (kind, expected_valid) in [
        ("ProxyProtocolTrust", true),
        ("FutureTrust", false),
        ("ProxyProtocolTrust", true),
    ] {
        let target: EdgionConfigData = serde_json::from_value(serde_json::json!({
            "apiVersion":"edgion.io/v1","kind":"EdgionConfigData","metadata":{"namespace":"default","name":"policy"},
            "spec":{"data":{"type":kind,"config":{"mode":"required"}}}
        }))
        .unwrap();
        runtime
            .edgion_config_data_store
            .update(HashMap::from([("default/policy".into(), target)]), &HashSet::new());
        let resolved = resolve_inbound_proxy_protocol(&gateway, &ctx, &resource_ref);
        if expected_valid {
            assert!(matches!(resolved, ResolvedInboundProxyProtocol::Ready { .. }));
        } else {
            assert!(matches!(
                resolved,
                ResolvedInboundProxyProtocol::Invalid {
                    code: ProxyProtocolConfigErrorCode::ReferenceWrongType,
                    ..
                }
            ));
        }
    }
}

#[tokio::test]
async fn gateway_plugin_reference_resolves_bare_source_but_reports_collision() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EdgionPluginsHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::EdgionPlugins;
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        16,
        Arc::new(EdgionPluginsHandler::new()),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    processor.set_raw_store(raw.clone());
    runtime.processor_registry.register(processor);
    let mut source = EdgionPlugins::new("plugins", Default::default());
    raw.upsert("plugins".into(), Arc::new(source.clone()));
    let gateway = make_gateway_with_plugin_annotation("default", "plugins");
    assert!(gateway_plugin_ref_errors(&gateway, &runtime).is_empty());
    source.metadata.namespace = Some("default".into());
    raw.upsert("default/plugins".into(), Arc::new(source));
    assert_eq!(
        gateway_plugin_ref_errors(&gateway, &runtime),
        ["EdgionPlugins reference default/plugins is ambiguous"]
    );
    raw.remove("plugins");
    assert!(gateway_plugin_ref_errors(&gateway, &runtime).is_empty());
}

#[tokio::test]
async fn gateway_cross_namespace_cleanup_preserves_same_name_peer() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let refs = &runtime.cross_ns_ref_mgr;
    let owner = ResourceRef::new(ResourceKind::Gateway, Some("app".into()), "dns-gateway".into());
    let peer = ResourceRef::new(ResourceKind::Gateway, Some("peer".into()), "dns-gateway".into());

    for ns in ["app", "peer"] {
        let _ = handler
            .parse(make_gateway_with_dns_resolver_ref(ns, "dns/resolver"), &ctx)
            .await;
    }
    assert!(refs.get_refs("dns").contains(&owner));

    // A coalesced delete and recreate reaches parse without an intervening on_delete.
    let replacement = make_gateway_with_dns_resolver_ref("app", "other/resolver");
    let _ = handler.parse(replacement, &ctx).await;
    assert_eq!(refs.get_refs("dns"), std::slice::from_ref(&peer));
    assert_eq!(refs.get_refs("other"), [owner]);

    let restored = make_gateway_with_dns_resolver_ref("app", "dns/resolver");
    let _ = handler.parse(restored.clone(), &ctx).await;
    assert!(refs.get_refs("other").is_empty());
    assert_eq!(refs.get_refs("dns").len(), 2);
    handler.on_delete(&restored, &ctx).await;
    assert_eq!(refs.get_refs("dns"), [peer]);
}

#[tokio::test]
async fn dns_gateway_actual_source_grant_transitions_and_invalid_owner_register_no_edges() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let mut source = make_gateway_with_dns_resolver_ref("default", "dns/resolver");
    source.metadata.name = Some("dns-gateway".into());
    source.metadata.namespace = None;
    for kind in [None, Some("Service"), Some("Gateway"), None] {
        runtime.ref_grant_store.remove("dns/allow");
        if let Some(kind) = kind {
            let group = if kind == "Service" {
                ""
            } else {
                "gateway.networking.k8s.io"
            };
            runtime.ref_grant_store.upsert("dns/allow".into(),Arc::new(serde_json::from_value(serde_json::json!({"metadata":{"namespace":"dns","name":"allow"},"spec":{"from":[{"group":group,"kind":kind,"namespace":"default"}],"to":[{"group":"edgion.io","kind":"LinkSys","name":"resolver"}]}})).unwrap()));
        }
        let ProcessResult::Continue(parsed) = handler.parse(source.clone(), &ctx).await else {
            panic!("parse")
        };
        assert_eq!(
            validate_gateway_dns_resolver_ref(&parsed, &runtime).is_none(),
            kind == Some("Gateway")
        );
        assert_eq!(
            runtime.cross_ns_ref_mgr.get_refs("dns"),
            vec![ResourceRef::new(ResourceKind::Gateway, None, "dns-gateway".into())]
        );
    }
    handler.on_delete(&source, &ctx).await;
    assert!(runtime.cross_ns_ref_mgr.get_refs("dns").is_empty());
    source.metadata.namespace = Some("".into());
    let ProcessResult::Continue(parsed) = handler.parse(source, &ctx).await else {
        panic!("parse")
    };
    assert!(validate_gateway_dns_resolver_ref(&parsed, &runtime).is_some());
    assert!(runtime.cross_ns_ref_mgr.get_refs("dns").is_empty());
}

#[tokio::test]
async fn actual_http_attachment_replaces_raw_dependencies_and_rejects_invalid_owner() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let mut source = make_gateway_with_plugin_annotation("default", "missing, /bad, default/good, bad/a/b");
    source.metadata.namespace = None;
    let _ = handler.parse(source.clone(), &ctx).await;
    let owner = ResourceRef::new(ResourceKind::Gateway, None, "plugin-gateway".into());
    assert_eq!(runtime.plugin_ref_mgr.get_refs("default/missing"), vec![owner.clone()]);
    assert_eq!(runtime.plugin_ref_mgr.get_refs("default/good"), vec![owner.clone()]);
    assert!(runtime.plugin_ref_mgr.get_refs("/bad").is_empty());
    assert!(runtime.plugin_ref_mgr.get_refs("bad/a/b").is_empty());
    assert!(
        gateway_plugin_ref_errors(&source, &runtime)
            .join("; ")
            .contains("not found"),
        "unwatched EP remains Missing error"
    );
    source
        .metadata
        .annotations
        .as_mut()
        .unwrap()
        .insert("edgion.io/edgion-plugins".into(), "replacement".into());
    let _ = handler.parse(source.clone(), &ctx).await;
    assert!(runtime.plugin_ref_mgr.get_refs("default/missing").is_empty());
    assert!(runtime.plugin_ref_mgr.get_refs("default/good").is_empty());
    assert_eq!(runtime.plugin_ref_mgr.get_refs("default/replacement"), vec![owner]);
    handler.on_delete(&source, &ctx).await;
    assert!(runtime.plugin_ref_mgr.get_refs("default/replacement").is_empty());
    source.metadata.name = None;
    let _ = handler.parse(source.clone(), &ctx).await;
    assert!(runtime.plugin_ref_mgr.get_refs("default/replacement").is_empty());
    assert!(gateway_plugin_ref_errors(&source, &runtime)
        .join("; ")
        .contains("invalid reference name"));
    source
        .metadata
        .annotations
        .as_mut()
        .unwrap()
        .insert("edgion.io/edgion-plugins".into(), " , \t\n".into());
    assert!(gateway_plugin_ref_errors(&source, &runtime).is_empty());
}

#[tokio::test]
async fn actual_invalid_gateway_owner_is_rejected_before_watched_plugin_selection() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EdgionPluginsHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::EdgionPlugins;

    use crate::conf_mgr::sync_runtime::resource_processor::RawStore;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct CountingPlugins {
        raw: LocalRawStore<EdgionPlugins>,
        reads: AtomicUsize,
    }
    impl RawStore<EdgionPlugins> for CountingPlugins {
        fn get(&self, key: &str) -> Option<Arc<EdgionPlugins>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.raw.get(key)
        }
        fn snapshot(&self) -> Vec<Arc<EdgionPlugins>> {
            self.raw.snapshot()
        }
    }
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        16,
        Arc::new(EdgionPluginsHandler::new()),
        runtime.clone(),
    ));
    let raw = Arc::new(CountingPlugins::default());
    processor.set_raw_store(raw.clone());
    runtime.processor_registry.register(processor);
    let mut source = EdgionPlugins::new("plugins", Default::default());
    raw.raw.upsert("plugins".into(), Arc::new(source.clone()));
    let mut owner = make_gateway_with_plugin_annotation("default", "plugins");
    assert!(gateway_plugin_ref_errors(&owner, &runtime).is_empty());
    assert_eq!(raw.reads.swap(0, Ordering::SeqCst), 2);
    owner.metadata.name = None;
    let error = gateway_plugin_ref_errors(&owner, &runtime).join("; ");
    assert!(error.contains("invalid reference name"), "{error}");
    source.metadata.namespace = Some("default".into());
    raw.raw.upsert("default/plugins".into(), Arc::new(source));
    assert_eq!(gateway_plugin_ref_errors(&owner, &runtime).join("; "), error);
    assert_eq!(raw.reads.load(Ordering::SeqCst), 0);
    owner.metadata.name = Some("plugin-gateway".into());
    assert!(gateway_plugin_ref_errors(&owner, &runtime)
        .join("; ")
        .contains("ambiguous"));
    assert_eq!(raw.reads.load(Ordering::SeqCst), 2);
}

// Keep the original lexical regression cases attached to a real Gateway fixture.
fn resolve_gateway_stream_plugin_ref(value: &str, namespace: &str) -> Result<String, String> {
    edgion_resources::resources::refs::plugin_attachment_fields::StreamPluginAttachment::Gateway(
        &make_gateway_with_annotation(namespace, value),
    )
    .key()
    .map(|key| key.unwrap())
    .map_err(|error| error.to_string())
}

#[tokio::test]
async fn stream_actual_owner_checks_precede_watched_reads_and_dependency_registration() {
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, RawStore};
    use edgion_resources::{EdgionStreamPlugins, ResourceKind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Counting {
        reads: AtomicUsize,
        raw: LocalRawStore<EdgionStreamPlugins>,
    }
    impl RawStore<EdgionStreamPlugins> for Counting {
        fn get(&self, key: &str) -> Option<Arc<EdgionStreamPlugins>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.raw.get(key)
        }
        fn snapshot(&self) -> Vec<Arc<EdgionStreamPlugins>> {
            self.raw.snapshot()
        }
    }
    struct Noop;
    impl ProcessorHandler<EdgionStreamPlugins> for Noop {}
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::new(
        "EdgionStreamPlugins",
        16,
        Arc::new(Noop),
        runtime.clone(),
    ));
    let raw = Arc::new(Counting::default());
    processor.set_raw_store(raw.clone());
    runtime.processor_registry.register(processor);
    raw.raw.upsert(
        "default/stream".into(),
        Arc::new(EdgionStreamPlugins::new(
            "stream",
            serde_json::from_value(serde_json::json!({})).unwrap(),
        )),
    );
    let mut gateway = make_gateway_with_annotation("default", "stream");
    gateway.metadata.namespace = None;
    assert!(validate_gateway_stream_plugin_ref(&gateway, &runtime).is_none());
    assert_eq!(raw.reads.swap(0, Ordering::SeqCst), 1);
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let owner = ResourceRef::new(ResourceKind::Gateway, None, "stream-gateway".into());
    let _ = handler.parse(gateway.clone(), &ctx).await;
    assert_eq!(
        runtime.stream_plugin_ref_mgr.get_refs("default/stream"),
        vec![owner.clone()]
    );
    gateway
        .metadata
        .annotations
        .as_mut()
        .unwrap()
        .insert("edgion.io/edgion-stream-plugins".into(), "missing".into());
    let _ = handler.parse(gateway.clone(), &ctx).await;
    assert!(runtime.stream_plugin_ref_mgr.get_refs("default/stream").is_empty());
    assert_eq!(runtime.stream_plugin_ref_mgr.get_refs("default/missing"), vec![owner]);
    handler.on_delete(&gateway, &ctx).await;
    assert!(runtime.stream_plugin_ref_mgr.get_refs("default/missing").is_empty());
    for (namespace, name, value) in [
        (None, None, "stream"),
        (Some(""), Some("stream-gateway"), "stream"),
        (None, Some("stream-gateway"), "default/stream"),
    ] {
        gateway.metadata.namespace = namespace.map(str::to_owned);
        gateway.metadata.name = name.map(str::to_owned);
        gateway
            .metadata
            .annotations
            .as_mut()
            .unwrap()
            .insert("edgion.io/edgion-stream-plugins".into(), value.into());
        raw.reads.store(0, Ordering::SeqCst);
        assert!(validate_gateway_stream_plugin_ref(&gateway, &runtime).is_some());
        let _ = handler.parse(gateway.clone(), &ctx).await;
        assert_eq!(raw.reads.load(Ordering::SeqCst), 0);
        assert!(runtime.stream_plugin_ref_mgr.get_refs("default/stream").is_empty());
        assert!(runtime.stream_plugin_ref_mgr.get_refs("default/missing").is_empty());
    }
}

fn actual_proxy_target(namespace: &str, visibility: &str) -> EdgionConfigData {
    serde_json::from_value(serde_json::json!({
        "metadata":{"name":"policy","namespace":namespace},
        "spec":{"visibility":visibility,"enable":true,"data":{"type":"ProxyProtocolTrust","config":{"mode":"required"}}}
    }))
    .unwrap()
}

#[test]
fn actual_proxy_owner_gate_prevents_decoy_reads_edges_and_stale_ready() {
    use std::cell::Cell;
    for (namespace, name, valid, target_namespace) in [
        (None, Some("gateway"), true, Some("default")),
        (Some(""), Some("gateway"), false, Some("default")),
        (Some(""), Some("gateway"), false, None),
        (Some("UPPER"), Some("gateway"), false, Some("default")),
        (None, None, false, Some("default")),
        (None, Some("bad/name"), false, Some("default")),
    ] {
        let runtime = Arc::new(ControllerRuntime::default());
        runtime.edgion_config_data_store.update(
            HashMap::from([
                ("default/policy".into(), actual_proxy_target("default", "Cluster")),
                ("/policy".into(), actual_proxy_target("", "Cluster")),
            ]),
            &HashSet::new(),
        );
        let ctx = proxy_protocol_test_context(runtime.clone());
        let annotation =
            serde_json::json!({"source":"resourceRef","resourceRef":{"name":"policy","namespace":target_namespace}})
                .to_string();
        let mut gateway = make_proxy_protocol_gateway(&annotation);
        gateway.metadata.namespace = namespace.map(str::to_owned);
        gateway.metadata.name = name.map(str::to_owned);
        gateway.spec.resolved_inbound_proxy_protocol = ResolvedInboundProxyProtocol::Ready {
            listener_names: vec!["http".into()],
            policy: CanonicalProxyProtocolTrustPolicy::Required {},
            source: ProxyProtocolPolicySourceKind::ResourceRef,
        };
        let owner = ResourceRef::new(
            ResourceKind::Gateway,
            gateway.metadata.namespace.clone(),
            gateway.metadata.name.clone().unwrap_or_default(),
        );
        let reads = Cell::new(0);
        gateway.spec.resolved_inbound_proxy_protocol =
            super::resolve_inbound_proxy_protocol_with_lookup(&gateway, &ctx, &owner, |ns, name| {
                reads.set(reads.get() + 1);
                runtime.edgion_config_data_store.get(Some(ns), name)
            });
        assert_eq!(reads.get(), usize::from(valid));
        if valid {
            assert!(matches!(
                gateway.spec.resolved_inbound_proxy_protocol,
                ResolvedInboundProxyProtocol::Ready { .. }
            ));
            assert_eq!(
                runtime.edgion_config_data_refs.get_refs("default/policy"),
                [ResourceRef::new(ResourceKind::Gateway, None, "gateway".into())]
            );
        } else {
            assert!(matches!(
                gateway.spec.resolved_inbound_proxy_protocol,
                ResolvedInboundProxyProtocol::Invalid {
                    code: ProxyProtocolConfigErrorCode::InvalidReference,
                    reference: None,
                    ..
                }
            ));
            assert!(runtime.edgion_config_data_refs.get_refs("default/policy").is_empty());
            assert!(runtime.edgion_config_data_refs.get_refs("/policy").is_empty());
            assert!(runtime.cross_ns_ref_mgr.get_refs("default").is_empty());
            GatewayHandler::new(None, None).update_status(&mut gateway, &ctx, &[]);
            assert!(gateway
                .status
                .as_ref()
                .unwrap()
                .conditions
                .as_ref()
                .unwrap()
                .iter()
                .any(|condition| condition.reason == "InvalidProxyProtocolConfig"));
            let http = gateway
                .status
                .as_ref()
                .unwrap()
                .listeners
                .as_ref()
                .unwrap()
                .iter()
                .find(|listener| listener.name == "http")
                .unwrap();
            assert!(http
                .conditions
                .iter()
                .any(|condition| condition.type_ == "Programmed" && condition.status == "False"));
        }
    }
}

#[test]
fn actual_proxy_parser_listener_and_inline_precedence_never_acquires_a_target() {
    for (raw, expected) in [
        (None, None),
        (Some(""), Some(ProxyProtocolConfigErrorCode::MalformedJson)),
        (
            Some(r#"{"source":"resourceRef","listeners":["udp"],"resourceRef":{"name":"policy"}}"#),
            Some(ProxyProtocolConfigErrorCode::InvalidListenerSelection),
        ),
        (
            Some(r#"{"source":"resourceRef","resourceRef":{"name":"bad/name"}}"#),
            Some(ProxyProtocolConfigErrorCode::InvalidReference),
        ),
        (Some(r#"{"source":"inline","config":{"mode":"required"}}"#), None),
    ] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = proxy_protocol_test_context(runtime);
        let mut gateway = make_proxy_protocol_gateway(raw.unwrap_or(""));
        gateway.metadata.name = None;
        if raw.is_none() {
            gateway.metadata.annotations = None;
        }
        let owner = ResourceRef::new(ResourceKind::Gateway, None, "".into());
        let result = super::resolve_inbound_proxy_protocol_with_lookup(&gateway, &ctx, &owner, |_, _| {
            panic!("early branch must not read target")
        });
        match expected {
            Some(expected) => {
                assert!(matches!(result,ResolvedInboundProxyProtocol::Invalid{code,..} if code==expected))
            }
            None if raw.is_none() => assert_eq!(result, ResolvedInboundProxyProtocol::Disabled),
            None => assert!(matches!(
                result,
                ResolvedInboundProxyProtocol::Ready {
                    source: ProxyProtocolPolicySourceKind::Inline,
                    ..
                }
            )),
        }
    }
}

#[test]
fn actual_proxy_typed_grant_visibility_and_target_failure_order_are_preserved() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime.clone());
    let mut gateway =
        make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"policy","namespace":"policy"}}"#);
    gateway.metadata.namespace = None;
    let owner = ResourceRef::new(ResourceKind::Gateway, None, "gateway".into());
    let resolve = |target: Option<EdgionConfigData>| {
        let reads = std::cell::Cell::new(0);
        let result = super::resolve_inbound_proxy_protocol_with_lookup(&gateway, &ctx, &owner, |ns, name| {
            assert_eq!((ns, name), ("policy", "policy"));
            reads.set(reads.get() + 1);
            target
        });
        assert_eq!(reads.get(), 1);
        result
    };
    let missing = resolve(None);
    assert!(matches!(
        missing,
        ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::ReferenceNotFound,
            ..
        }
    ));
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("policy/policy"),
        [ResourceRef::new(ResourceKind::Gateway, None, "gateway".into())]
    );
    assert_eq!(
        runtime.cross_ns_ref_mgr.get_refs("policy").as_slice(),
        std::slice::from_ref(&owner)
    );
    assert!(matches!(
        resolve(Some(actual_proxy_target("policy", "Cluster"))),
        ResolvedInboundProxyProtocol::Ready { .. }
    ));
    for from_kind in ["Service", "Gateway", "Service", "Gateway"] {
        runtime.ref_grant_store.upsert("policy/allow".into(),Arc::new(serde_json::from_value(serde_json::json!({
            "metadata":{"namespace":"policy","name":"allow"},"spec":{"from":[{"group":"gateway.networking.k8s.io","kind":from_kind,"namespace":"default"}],"to":[{"group":"edgion.io","kind":"EdgionConfigData","name":"policy"}]}
        })).unwrap()));
        let result = resolve(Some(actual_proxy_target("policy", "Namespace")));
        if from_kind == "Gateway" {
            assert!(matches!(result, ResolvedInboundProxyProtocol::Ready { .. }));
        } else {
            assert!(matches!(
                result,
                ResolvedInboundProxyProtocol::Invalid {
                    code: ProxyProtocolConfigErrorCode::ReferenceNotPermitted,
                    ..
                }
            ));
        }
    }
    runtime.ref_grant_store.remove("policy/allow");
    let mut disabled = actual_proxy_target("policy", "Namespace");
    disabled.spec.enable = false;
    assert!(matches!(
        resolve(Some(disabled)),
        ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::ReferenceNotPermitted,
            ..
        }
    ));
    for (field, value, expected) in [
        (
            "enable",
            serde_json::json!(false),
            ProxyProtocolConfigErrorCode::ReferenceDisabled,
        ),
        (
            "active",
            serde_json::json!("future"),
            ProxyProtocolConfigErrorCode::ReferenceActiveUnsupported,
        ),
        (
            "data",
            serde_json::json!({"type":"FutureTrust","config":{"mode":"required"}}),
            ProxyProtocolConfigErrorCode::ReferenceWrongType,
        ),
        (
            "data",
            serde_json::json!({"type":"ProxyProtocolTrust","config":{"mode":"trustedSources","trustedCidrs":[]}}),
            ProxyProtocolConfigErrorCode::ReferenceInvalidPolicy,
        ),
    ] {
        let mut target = serde_json::to_value(actual_proxy_target("policy", "Cluster")).unwrap();
        target["spec"][field] = value;
        assert!(
            matches!(resolve(Some(serde_json::from_value(target).unwrap())),ResolvedInboundProxyProtocol::Invalid{code,..} if code==expected)
        );
    }
}

#[tokio::test]
async fn actual_proxy_raw_none_owner_retargets_clears_and_recovers_without_stale_edges() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = proxy_protocol_test_context(runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let mut gateway =
        make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"policy","namespace":"policy"}}"#);
    gateway.metadata.namespace = None;
    let owner = ResourceRef::new(ResourceKind::Gateway, None, "gateway".into());
    let _ = handler.parse(gateway.clone(), &ctx).await;
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("policy/policy"),
        [ResourceRef::new(ResourceKind::Gateway, None, "gateway".into())]
    );
    assert_eq!(runtime.cross_ns_ref_mgr.get_refs("policy"), [owner]);
    gateway.metadata.annotations.as_mut().unwrap().insert(
        "edgion.io/inbound-proxy-protocol".into(),
        r#"{"source":"resourceRef","resourceRef":{"name":"replacement"}}"#.into(),
    );
    let _ = handler.parse(gateway.clone(), &ctx).await;
    assert!(runtime.edgion_config_data_refs.get_refs("policy/policy").is_empty());
    assert!(runtime.cross_ns_ref_mgr.get_refs("policy").is_empty());
    assert_eq!(
        runtime.edgion_config_data_refs.get_refs("default/replacement"),
        [ResourceRef::new(ResourceKind::Gateway, None, "gateway".into())]
    );
    handler.on_delete(&gateway, &ctx).await;
    assert!(runtime
        .edgion_config_data_refs
        .get_refs("default/replacement")
        .is_empty());
}

fn native_tls_gateway() -> Gateway {
    serde_json::from_value(serde_json::json!({"metadata":{"name":"edge","namespace":"default"},"spec":{"gatewayClassName":"edge",
        "listeners":[{"name":"https","protocol":"HTTPS","port":443,"tls":{"mode":"Terminate"}}],
        "tls":{"frontend":{"default":{"validation":{"caCertificateRefs":[{"group":"","kind":"Secret","name":"ca"}]}}}}}})).unwrap()
}

// These isolated fixtures have no peer requeues; parsing must complete from cached stores.
fn native_tls_parse_observed(gateway: Gateway, ctx: &HandlerContext) -> (Gateway, Vec<&'static str>) {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    crate::conf_mgr::sync_runtime::resource_processor::credential::pipeline::observe_bound_reads(|| {
        let handler = GatewayHandler::new(None, None);
        let mut parse = std::pin::pin!(handler.parse(gateway, ctx));
        let Poll::Ready(ProcessResult::Continue(parsed)) = parse.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("Gateway parse must finish without IO or suspension");
        };
        parsed
    })
}

fn native_tls_ca_pem() -> Vec<u8> {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["client.example.com".into()]).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.self_signed(&key).unwrap().pem().into_bytes()
}

#[test]
fn native_frontend_validate_and_parse_bound_oversized_vectors_before_traversal() {
    for per_port in [false, true] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
        let mut gateway = native_tls_gateway();
        let frontend = gateway.spec.tls.as_mut().unwrap().frontend.as_mut().unwrap();
        let malformed = FrontendTLSValidation {
            ca_certificate_refs: vec![
                FrontendCACertificateRef {
                    group: "core".into(),
                    kind: "Invalid".into(),
                    name: "".into(),
                    namespace: Some("target".into())
                };
                edgion_common::tls_validation::MAX_CA_REFERENCE_COUNT + 1
            ],
            mode: None,
        };
        if per_port {
            frontend.per_port = Some(vec![
                GatewayFrontendTLSPerPort {
                    port: -1,
                    tls: GatewayFrontendTLSDefault {
                        validation: Some(malformed)
                    }
                };
                edgion_resources::resources::gateway::MAX_GATEWAY_FRONTEND_PER_PORT
                    + 1
            ]);
        } else {
            frontend.default.validation = Some(malformed);
        }
        let errors = GatewayHandler::new(None, None).validate(&gateway, &ctx);
        assert_eq!(errors.len(), 1, "must not emit per-entry errors: {errors:?}");
        assert!(errors[0].contains(if per_port { "perPort" } else { "caCertificateRefs" }));
        assert!(errors[0].contains("at most"));
        let (parsed, reads) = native_tls_parse_observed(gateway, &ctx);
        assert!(reads.is_empty(), "{reads:?}");
        let tls = parsed.spec.listeners.as_ref().unwrap()[0].tls.as_ref().unwrap();
        assert!(tls.frontend_validation.is_none());
        assert!(tls.resolved_frontend_ca_refs.is_none());
        assert_eq!(
            tls.frontend_matcher_eligibility,
            Some(FrontendMatcherEligibility::StrictReject)
        );
        let owner = ResourceRef::new(ResourceKind::Gateway, Some("default".into()), "edge".into());
        assert!(runtime
            .frontend_ca_ref_manager
            .get_dependencies(&owner.key())
            .is_empty());
        assert!(runtime.cross_ns_ref_mgr.get_refs("target").is_empty());
    }
}

#[test]
fn native_gateway_character_names_and_omitted_owner_namespace_reach_exact_store() {
    for length in [253, 254] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
        let name = "é".repeat(length);
        let mut gateway = native_tls_gateway();
        gateway.metadata.namespace = None;
        gateway
            .spec
            .tls
            .as_mut()
            .unwrap()
            .frontend
            .as_mut()
            .unwrap()
            .default
            .validation
            .as_mut()
            .unwrap()
            .ca_certificate_refs[0]
            .name = name.clone();
        runtime.secret_store.update(
            HashMap::from([(
                format!("default/{name}"),
                Secret {
                    metadata: kube::api::ObjectMeta {
                        name: Some(name.clone()),
                        namespace: Some("default".into()),
                        ..Default::default()
                    },
                    data: Some(BTreeMap::from([("ca.crt".into(), ByteString(native_tls_ca_pem()))])),
                    ..Default::default()
                },
            )]),
            &HashSet::new(),
        );
        let errors = GatewayHandler::new(None, None).validate(&gateway, &ctx);
        assert_eq!(errors.is_empty(), length == 253);
        let (mut parsed, reads) = native_tls_parse_observed(gateway, &ctx);
        let owner = ResourceRef::new(ResourceKind::Gateway, None, "edge".into());
        if length == 253 {
            assert_eq!(reads, ["authorization", "secret", "secret"]);
            let outcome = &parsed.spec.listeners.as_ref().unwrap()[0]
                .tls
                .as_ref()
                .unwrap()
                .resolved_frontend_ca_refs
                .as_ref()
                .unwrap()[0];
            assert_eq!(outcome.source.namespace, "default");
            assert_eq!(outcome.source.name, name);
            assert!(outcome.ca_certificate.is_some());
            assert!(outcome.error.is_none());
            assert_eq!(runtime.frontend_ca_ref_manager.get_dependencies(&owner.key()).len(), 1);
            let (_, status_reads) =
                crate::conf_mgr::sync_runtime::resource_processor::credential::pipeline::observe_bound_reads(|| {
                    GatewayHandler::new(None, None).update_status(&mut parsed, &ctx, &errors);
                });
            assert!(status_reads.is_empty());
        } else {
            assert!(reads.is_empty());
            assert!(runtime
                .frontend_ca_ref_manager
                .get_dependencies(&owner.key())
                .is_empty());
        }
    }
}

#[tokio::test]
async fn native_gateway_ca_repair_grant_revocation_retarget_and_delete_clear_edges() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let mut gateway = native_tls_gateway();
    gateway
        .spec
        .tls
        .as_mut()
        .unwrap()
        .frontend
        .as_mut()
        .unwrap()
        .default
        .validation
        .as_mut()
        .unwrap()
        .ca_certificate_refs[0]
        .namespace = Some("target".into());
    let outcome = |gateway: &Gateway| {
        gateway.spec.listeners.as_ref().unwrap()[0]
            .tls
            .as_ref()
            .unwrap()
            .resolved_frontend_ca_refs
            .as_ref()
            .unwrap()[0]
            .error
    };
    let (denied, reads) = native_tls_parse_observed(gateway.clone(), &ctx);
    assert_eq!(reads, ["authorization"]);
    assert_eq!(outcome(&denied), Some(FrontendCAResolutionError::RefNotPermitted));
    let owner = ResourceRef::new(ResourceKind::Gateway, Some("default".into()), "edge".into());
    assert!(runtime.cross_ns_ref_mgr.get_refs("target").contains(&owner));
    let typed_key = FrontendCaSourceKey::new(FrontendCaSourceKind::Secret, "target", "ca").index_key();
    assert!(runtime.frontend_ca_ref_manager.get_refs(&typed_key).contains(&owner));
    runtime.ref_grant_store.upsert("target/allow".into(), Arc::new(serde_json::from_value(serde_json::json!({
        "metadata":{"name":"allow","namespace":"target"},"spec":{"from":[{"group":"gateway.networking.k8s.io","kind":"Gateway","namespace":"default"}],"to":[{"group":"","kind":"Secret","name":"ca"}]}
    })).unwrap()));
    let (missing, reads) = native_tls_parse_observed(denied, &ctx);
    assert_eq!(reads, ["authorization", "secret"]);
    assert_eq!(outcome(&missing), Some(FrontendCAResolutionError::NotFound));
    runtime.secret_store.update(
        HashMap::from([(
            "target/ca".into(),
            Secret {
                metadata: kube::api::ObjectMeta {
                    name: Some("ca".into()),
                    namespace: Some("target".into()),
                    ..Default::default()
                },
                data: Some(BTreeMap::from([("ca.crt".into(), ByteString(native_tls_ca_pem()))])),
                ..Default::default()
            },
        )]),
        &HashSet::new(),
    );
    let (repaired, _) = native_tls_parse_observed(missing, &ctx);
    assert_eq!(outcome(&repaired), None);
    runtime.ref_grant_store.remove("target/allow");
    let (revoked, _) = native_tls_parse_observed(repaired, &ctx);
    assert_eq!(outcome(&revoked), Some(FrontendCAResolutionError::RefNotPermitted));
    assert!(revoked.spec.listeners.as_ref().unwrap()[0]
        .tls
        .as_ref()
        .unwrap()
        .resolved_frontend_ca_refs
        .as_ref()
        .unwrap()[0]
        .ca_certificate
        .is_none());
    gateway
        .spec
        .tls
        .as_mut()
        .unwrap()
        .frontend
        .as_mut()
        .unwrap()
        .default
        .validation
        .as_mut()
        .unwrap()
        .ca_certificate_refs[0]
        .namespace = None;
    let (retargeted, _) = native_tls_parse_observed(gateway, &ctx);
    assert!(runtime.frontend_ca_ref_manager.get_refs(&typed_key).is_empty());
    assert!(runtime.cross_ns_ref_mgr.get_refs("target").is_empty());
    assert_eq!(runtime.frontend_ca_ref_manager.get_dependencies(&owner.key()).len(), 1);
    handler.on_delete(&retargeted, &ctx).await;
    assert!(runtime
        .frontend_ca_ref_manager
        .get_dependencies(&owner.key())
        .is_empty());
}

#[test]
fn native_gateway_serving_ordinals_backend_and_invalid_alias_are_independent() {
    use edgion_resources::resources::gateway::ServingCertificateResolutionError as Error;
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    runtime.secret_store.update(
        HashMap::from([(
            "default/good".into(),
            Secret {
                metadata: kube::api::ObjectMeta {
                    name: Some("good".into()),
                    namespace: Some("default".into()),
                    ..Default::default()
                },
                data: Some(BTreeMap::from([("tls.crt".into(), ByteString(b"material".to_vec()))])),
                ..Default::default()
            },
        )]),
        &HashSet::new(),
    );
    let gateway: Gateway = serde_json::from_value(
        serde_json::json!({"metadata":{"name":"edge"},"spec":{"gatewayClassName":"edge",
        "listeners":[{"name":"https","protocol":"HTTPS","port":443,"tls":{"certificateRefs":[
            {"name":"good"}, {"name":"denied","namespace":"target"}, {"name":"missing"}, {"name":"good","group":"core"}
        ]}}],"tls":{"backend":{"clientCertificateRef":{"name":"good"}}}}}),
    )
    .unwrap();
    let (parsed, reads) = native_tls_parse_observed(gateway, &ctx);
    assert_eq!(
        reads,
        [
            "authorization",
            "secret",
            "secret",
            "authorization",
            "secret",
            "secret",
            "authorization",
            "authorization",
            "secret",
            "secret"
        ]
    );
    let outcomes = parsed.spec.listeners.as_ref().unwrap()[0]
        .tls
        .as_ref()
        .unwrap()
        .resolved_certificate_refs
        .as_ref()
        .unwrap();
    assert_eq!(outcomes.len(), 4);
    for (index, expected) in [
        None,
        Some(Error::RefNotPermitted),
        Some(Error::NotFound),
        Some(Error::InvalidReference),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(outcomes[index].index, index as u16);
        assert_eq!(outcomes[index].error, expected);
        assert_eq!(outcomes[index].secret.is_some(), index == 0);
    }
    assert!(parsed
        .spec
        .tls
        .as_ref()
        .unwrap()
        .backend
        .as_ref()
        .unwrap()
        .resolved_client_certificate
        .is_some());
    let owner = ResourceRef::new(ResourceKind::Gateway, None, "edge".into());
    assert_eq!(runtime.secret_ref_manager.get_dependencies(&owner.key()).len(), 3);
    assert!(runtime
        .frontend_ca_ref_manager
        .get_dependencies(&owner.key())
        .is_empty());
}

#[test]
fn native_gateway_scrubs_forged_material_in_inactive_passthrough_and_overcap_fields() {
    let forged_ca = ResolvedFrontendCAReference {
        index: 0,
        source: FrontendCASourceIdentity {
            kind: FrontendCASourceKind::Secret,
            namespace: "target".into(),
            name: "forged".into(),
        },
        ca_certificate: Some(ByteString(b"forged-private".to_vec())),
        error: None,
    };
    for mode in ["inactive", "passthrough", "overcap", "unsupported"] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
        let mut gateway = native_tls_gateway();
        gateway.spec.tls = Some(GatewaySpecTLS {
            backend: Some(GatewayBackendTLS {
                resolved_client_certificate_error: None,
                client_certificate_ref: None,
                resolved_client_certificate: Some(Secret::default()),
            }),
            frontend: None,
        });
        let tls = gateway.spec.listeners.as_mut().unwrap()[0].tls.as_mut().unwrap();
        tls.frontend_validation = Some(frontend_validation("Secret", "forged", None));
        tls.resolved_frontend_ca_refs = Some(vec![forged_ca.clone()]);
        tls.resolved_certificate_refs = Some(vec![ResolvedServingCertificateReference {
            index: 0,
            source: ServingCertificateSourceIdentity {
                group: "".into(),
                kind: "Secret".into(),
                namespace: "target".into(),
                name: "forged".into(),
            },
            secret: Some(Secret::default()),
            error: None,
        }]);
        if mode == "passthrough" {
            tls.mode = Some(GatewayTlsMode::Passthrough);
        }
        if mode == "overcap" {
            tls.certificate_refs = Some(vec![
                SecretObjectReference {
                    group: None,
                    kind: None,
                    name: "forged".into(),
                    namespace: Some("target".into())
                };
                edgion_common::tls_validation::MAX_SERVING_CERTIFICATE_REFS + 1
            ]);
        }
        if mode == "unsupported" {
            gateway.spec.infrastructure = Some(serde_json::json!({}));
        }
        let (parsed, reads) = native_tls_parse_observed(gateway, &ctx);
        assert!(reads.is_empty(), "{mode}: {reads:?}");
        assert!(parsed
            .spec
            .tls
            .as_ref()
            .unwrap()
            .backend
            .as_ref()
            .unwrap()
            .resolved_client_certificate
            .is_none());
        if let Some(listeners) = parsed.spec.listeners.as_ref() {
            let tls = listeners[0].tls.as_ref().unwrap();
            assert!(tls.resolved_frontend_ca_refs.is_none());
            assert!(tls.resolved_certificate_refs.is_none());
        } else {
            assert_eq!(mode, "unsupported");
        }
        let owner = ResourceRef::new(ResourceKind::Gateway, Some("default".into()), "edge".into());
        assert!(runtime.secret_ref_manager.get_dependencies(&owner.key()).is_empty());
        assert!(runtime
            .frontend_ca_ref_manager
            .get_dependencies(&owner.key())
            .is_empty());
        assert!(runtime.cross_ns_ref_mgr.get_refs("target").is_empty());
    }
}

#[test]
fn native_frontend_ca_acquisition_keeps_independent_aggregate_bounds_and_der_dedup() {
    let pem = native_tls_ca_pem();
    for case in ["dedup", "single-too-large", "aggregate-too-large"] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
        let mut gateway = native_tls_gateway();
        let count = if case == "single-too-large" { 1 } else { 16 };
        let mut material = pem.clone();
        if case == "single-too-large" {
            material.resize(edgion_common::tls_validation::MAX_CA_BUNDLE_BYTES_PER_REF + 1, b' ');
        }
        if case == "aggregate-too-large" {
            material.resize(70_000, b' ');
        }
        let refs = &mut gateway
            .spec
            .tls
            .as_mut()
            .unwrap()
            .frontend
            .as_mut()
            .unwrap()
            .default
            .validation
            .as_mut()
            .unwrap()
            .ca_certificate_refs;
        refs.clear();
        for index in 0..count {
            let name = format!("ca-{index}");
            let kind = if index % 2 == 0 { "Secret" } else { "ConfigMap" };
            refs.push(FrontendCACertificateRef {
                group: "".into(),
                kind: kind.into(),
                name: name.clone(),
                namespace: None,
            });
            let metadata = kube::api::ObjectMeta {
                name: Some(name.clone()),
                namespace: Some("default".into()),
                ..Default::default()
            };
            if kind == "Secret" {
                runtime.secret_store.update(
                    HashMap::from([(
                        format!("default/{name}"),
                        Secret {
                            metadata,
                            data: Some(BTreeMap::from([("ca.crt".into(), ByteString(material.clone()))])),
                            ..Default::default()
                        },
                    )]),
                    &HashSet::new(),
                );
            } else {
                runtime.configmap_store.update(
                    HashMap::from([(
                        format!("default/{name}"),
                        ConfigMap {
                            metadata,
                            data: Some(BTreeMap::from([(
                                "ca.crt".into(),
                                String::from_utf8(material.clone()).unwrap(),
                            )])),
                            ..Default::default()
                        },
                    )]),
                    &HashSet::new(),
                );
            }
        }
        let (parsed, reads) = native_tls_parse_observed(gateway, &ctx);
        assert_eq!(reads.len(), count * 3);
        let outcomes = parsed.spec.listeners.as_ref().unwrap()[0]
            .tls
            .as_ref()
            .unwrap()
            .resolved_frontend_ca_refs
            .as_ref()
            .unwrap();
        assert_eq!(outcomes.len(), count);
        match case {
            "dedup" => assert!(outcomes
                .iter()
                .all(|outcome| outcome.error.is_none() && outcome.ca_certificate.is_some())),
            "single-too-large" => assert_eq!(outcomes[0].error, Some(FrontendCAResolutionError::InvalidCertificate)),
            _ => {
                assert!(outcomes[..14].iter().all(|outcome| outcome.error.is_none()));
                assert!(outcomes[14..].iter().all(|outcome| outcome.error
                    == Some(FrontendCAResolutionError::InvalidCertificate)
                    && outcome.ca_certificate.is_none()));
            }
        }
    }
}

#[test]
fn native_frontend_aggregate_certificate_count_distinguishes_shared_from_unique_der() {
    let certificates = (0..1032).map(|_| native_tls_ca_pem()).collect::<Vec<_>>();
    assert!(
        certificates.iter().map(Vec::len).sum::<usize>() < edgion_common::tls_validation::MAX_CA_BUNDLE_BYTES_AGGREGATE
    );
    for shared in [true, false] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
        let mut gateway = native_tls_gateway();
        let refs = &mut gateway
            .spec
            .tls
            .as_mut()
            .unwrap()
            .frontend
            .as_mut()
            .unwrap()
            .default
            .validation
            .as_mut()
            .unwrap()
            .ca_certificate_refs;
        refs.clear();
        for index in 0..8 {
            let start = if shared { 0 } else { index * 129 };
            let material = certificates[start..start + 129].concat();
            assert!(material.len() < edgion_common::tls_validation::MAX_CA_BUNDLE_BYTES_PER_REF);
            assert_eq!(
                edgion_common::tls_validation::parse_canonical_ca_bundle(&material)
                    .unwrap()
                    .certificates_der
                    .len(),
                129
            );
            let name = format!("bundle-{index}");
            refs.push(FrontendCACertificateRef {
                group: "".into(),
                kind: "Secret".into(),
                name: name.clone(),
                namespace: None,
            });
            runtime.secret_store.update(
                HashMap::from([(
                    format!("default/{name}"),
                    Secret {
                        metadata: kube::api::ObjectMeta {
                            name: Some(name),
                            namespace: Some("default".into()),
                            ..Default::default()
                        },
                        data: Some(BTreeMap::from([("ca.crt".into(), ByteString(material))])),
                        ..Default::default()
                    },
                )]),
                &HashSet::new(),
            );
        }
        let (parsed, reads) = native_tls_parse_observed(gateway, &ctx);
        assert_eq!(reads.len(), 24);
        let outcomes = parsed.spec.listeners.as_ref().unwrap()[0]
            .tls
            .as_ref()
            .unwrap()
            .resolved_frontend_ca_refs
            .as_ref()
            .unwrap();
        assert_eq!(outcomes.len(), 8);
        assert!(outcomes[..7]
            .iter()
            .all(|outcome| outcome.error.is_none() && outcome.ca_certificate.is_some()));
        if shared {
            assert!(outcomes[7].error.is_none() && outcomes[7].ca_certificate.is_some());
        } else {
            assert_eq!(outcomes[7].error, Some(FrontendCAResolutionError::InvalidCertificate));
            assert!(outcomes[7].ca_certificate.is_none());
        }
    }
}

#[tokio::test]
async fn offline_listener_port_bounds_withdraw_invalid_generations_and_recover() {
    use crate::conf_mgr::conf_center::common::parse_resource_content_offline;
    use crate::conf_mgr::sync_runtime::resource_processor::proxy_protocol_listener_policy::{
        ProxyProtocolListenerContribution, ProxyProtocolPolicyDeclaration,
    };
    use edgion_resources::listener_key::ListenerKey;
    use std::time::Duration;

    fn source(version: &str, port: i32) -> Gateway {
        parse_resource_content_offline(
            &serde_json::json!({
                "apiVersion": format!("gateway.networking.k8s.io/{version}"), "kind": "Gateway",
                "metadata": {"namespace": "ports", "name": "gateway", "generation": 1},
                "spec": {"gatewayClassName": "test", "listeners": [
                    {"name": "http", "protocol": "HTTP", "port": 80},
                    {"name": "bounded", "protocol": "HTTP", "port": port}
                ]}
            })
            .to_string(),
        )
        .unwrap()
    }

    async fn apply(processor: &ResourceProcessor<Gateway>, gateway: Gateway) {
        processor.on_event_key("ports/gateway".into()).await;
        let queue = processor.workqueue();
        let item = tokio::time::timeout(Duration::from_secs(1), queue.dequeue())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.key, "ports/gateway");
        processor
            .process_work_item(&item.key, Some(gateway), None, item.trigger_chain)
            .await;
        queue.done(&item.key);
    }

    fn assert_status(processor: &ResourceProcessor<Gateway>, valid: bool) {
        let published = processor.get("ports/gateway").unwrap();
        let status = published.spec.current_status.as_ref().unwrap();
        for name in ["Accepted", "Programmed"] {
            let condition = status
                .conditions
                .as_ref()
                .unwrap()
                .iter()
                .find(|condition| condition.type_ == name)
                .unwrap();
            assert_eq!(condition.status, if valid { "True" } else { "False" });
            if !valid && name == "Accepted" {
                assert_eq!(condition.message, "spec.listeners[1].port must be within 1..=65535");
            }
        }
        assert_eq!(published.spec.listeners.is_some(), valid);
    }

    for version in ["v1", "v1beta1"] {
        let runtime = Arc::new(ControllerRuntime::default());
        let processor = Arc::new(ResourceProcessor::new(
            "Gateway",
            16,
            Arc::new(GatewayHandler::new(None, None)),
            runtime.clone(),
        ));
        runtime.processor_registry.register(processor.clone());
        processor.on_init_apply(source(version, 1), None).await;
        processor.on_init_done();
        assert_status(&processor, true);
        assert_eq!(runtime.listener_port_manager.stats(), (2, 1));

        for port in [i32::MIN, -1, 0, 65536, 65537, i32::MAX] {
            apply(&processor, source(version, port)).await;
            assert_status(&processor, false);
            assert_eq!(runtime.listener_port_manager.stats(), (0, 0), "port={port}");

            // A differing peer policy would conflict with any stale Disabled
            // contribution at an old or truncated socket identity.
            let keys: std::collections::BTreeSet<u16> = [80, 1, 65535, port as u16].into_iter().collect();
            runtime.proxy_protocol_listener_policy.replace_gateway_contributions(
                "probe/peer",
                keys.into_iter()
                    .map(|port| ProxyProtocolListenerContribution {
                        listener_name: format!("probe-{port}"),
                        listener_key: ListenerKey::new(format!("0.0.0.0:{port}").parse().unwrap(), "HTTP"),
                        deployment_scope: String::new(),
                        declaration: ProxyProtocolPolicyDeclaration::Required,
                    })
                    .collect(),
            );
            assert!(runtime
                .proxy_protocol_listener_policy
                .conflicting_listener_names("probe/peer")
                .is_empty());
            runtime
                .proxy_protocol_listener_policy
                .replace_gateway_contributions("probe/peer", Vec::new());

            for valid_port in [1, 65535] {
                apply(&processor, source(version, valid_port)).await;
                assert_status(&processor, true);
                assert_eq!(runtime.listener_port_manager.stats(), (2, 1));
            }
        }
    }
}

async fn shared_listener_runtime() -> Arc<ControllerRuntime> {
    let runtime = Arc::new(ControllerRuntime::new());
    let classes = Arc::new(ResourceProcessor::<edgion_resources::GatewayClass>::new(
        "GatewayClass",
        16,
        Arc::new(super::super::GatewayClassHandler::new(
            super::super::GatewayClassOwnership::new("edgion.io/gateway-controller".into()),
        )),
        runtime.clone(),
    ));
    runtime.processor_registry.register(classes.clone());
    classes
        .on_init_apply(
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": "shared"}, "spec": {"controllerName": "edgion.io/gateway-controller"}
            }))
            .unwrap(),
            None,
        )
        .await;
    runtime
}

fn protocol_gateway(name: &str, protocols: &[&str]) -> Gateway {
    use serde_json::json;
    let listeners = protocols
        .iter()
        .enumerate()
        .map(|(index, &protocol)| {
            let mut entry = json!({"name": format!("entry-{index}"), "port": 8443, "protocol": protocol});
            if !matches!(protocol, "TCP" | "UDP") {
                entry["hostname"] = json!(format!("host-{index}.example.com"));
            }
            if protocol == "TLS" {
                entry["tls"] = json!({"mode":"Passthrough"});
            } else if protocol == "HTTPS" {
                entry["tls"] = json!({"mode":"Terminate", "options":{"edgion.io/cert-provider":"EdgionTls"}});
            }
            entry
        })
        .collect::<Vec<_>>();
    serde_json::from_value(json!({
        "metadata":{"name":name, "namespace":"test", "generation":1},
        "spec":{"gatewayClassName":"shared", "listeners":listeners}
    }))
    .unwrap()
}

fn assert_protocol_admission(gateway: &Gateway, admitted: &[bool]) {
    assert_listener_admission(gateway, admitted, "ProtocolConflict");
}

fn assert_listener_admission(gateway: &Gateway, admitted: &[bool], conflict_reason: &str) {
    use edgion_resources::resources::gateway::gateway_listener_is_conflicted;
    let status = gateway.spec.current_status.as_ref().unwrap();
    let listeners = status.listeners.as_ref().unwrap();
    assert_eq!(listeners.len(), admitted.len());
    for (index, &allowed) in admitted.iter().enumerate() {
        let name = format!("entry-{index}");
        let listener = listeners.iter().find(|listener| listener.name == name).unwrap();
        assert_eq!(gateway_listener_is_conflicted(gateway, &name), !allowed);
        for kind in ["Conflicted", "Accepted", "Programmed"] {
            let condition = listener
                .conditions
                .iter()
                .find(|condition| condition.type_ == kind)
                .unwrap();
            let positive = if kind == "Conflicted" { !allowed } else { allowed };
            assert_eq!(
                condition.status,
                if positive { "True" } else { "False" },
                "{condition:?}"
            );
            if !allowed && kind != "Programmed" {
                assert_eq!(condition.reason, conflict_reason);
            }
        }
    }
    let conditions = status.conditions.as_ref().unwrap();
    assert_eq!(
        conditions
            .iter()
            .any(|c| c.type_ == "ListenersNotValid" && c.status == "True"),
        admitted.contains(&false)
    );
    for kind in ["Accepted", "Programmed"] {
        let condition = conditions.iter().find(|c| c.type_ == kind).unwrap();
        assert_eq!(
            condition.status,
            if admitted.contains(&true) { "True" } else { "False" }
        );
    }
}

#[tokio::test]
async fn processor_distinguishes_udp_and_rejects_incompatible_tcp_protocols() {
    for (protocols, admitted) in [
        (vec!["TCP", "UDP"], vec![true, true]),
        (vec!["HTTP", "TCP"], vec![false, false]),
        (vec!["HTTP", "HTTPS"], vec![false, false]),
        (vec!["HTTPS", "TLS"], vec![false, false]),
        (vec!["TLS", "HTTP", "UDP"], vec![false, false, true]),
        (vec!["HTTP", "TCP", "HTTP", "UDP"], vec![false, false, false, true]),
        (vec!["HTTPS", "HTTPS", "UDP"], vec![true, true, true]),
    ] {
        let runtime = shared_listener_runtime().await;
        let processor = ResourceProcessor::new("Gateway", 16, Arc::new(GatewayHandler::new(None, None)), runtime);
        processor
            .on_init_apply(protocol_gateway("edge", &protocols), None)
            .await;
        assert_protocol_admission(&processor.get("test/edge").unwrap(), &admitted);
    }
}

#[tokio::test]
async fn incompatible_protocols_and_mixed_tls_modes_leave_no_distinct_listener() {
    let runtime = shared_listener_runtime().await;
    let processor = ResourceProcessor::new("Gateway", 16, Arc::new(GatewayHandler::new(None, None)), runtime);
    let mut gateway = protocol_gateway("edge", &["HTTP", "TCP", "TLS", "TLS"]);
    let listeners = gateway.spec.listeners.as_mut().unwrap();
    listeners[2].port = 443;
    listeners[3].port = 443;
    listeners[2].tls.as_mut().unwrap().mode = Some(GatewayTlsMode::Terminate);
    processor.on_init_apply(gateway, None).await;
    assert_protocol_admission(&processor.get("test/edge").unwrap(), &[false; 4]);
}

#[tokio::test]
async fn shared_protocol_rejection_preserves_transition_times_until_recovery() {
    let runtime = shared_listener_runtime().await;
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime);
    let handler = GatewayHandler::new(None, None);
    let mut owner = protocol_gateway("owner", &["TCP"]);
    let mut peer = protocol_gateway("peer", &["HTTP"]);
    handler.update_status(&mut owner, &ctx, &[]);
    handler.update_status(&mut peer, &ctx, &[]);
    let status = peer.status.as_mut().unwrap();
    let old = "2020-01-01T00:00:00Z";
    for condition in status
        .conditions
        .iter_mut()
        .flatten()
        .chain(status.listeners.as_mut().unwrap()[0].conditions.iter_mut())
    {
        condition.last_transition_time = old.into();
    }
    peer.metadata.generation = Some(2);
    handler.update_status(&mut peer, &ctx, &[]);
    let status = peer.status.as_ref().unwrap();
    assert!(status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "ListenersNotValid"));
    for condition in status
        .conditions
        .iter()
        .flatten()
        .chain(status.listeners.as_ref().unwrap()[0].conditions.iter())
    {
        assert_eq!(condition.last_transition_time, old, "{condition:?}");
        assert_eq!(condition.observed_generation, Some(2));
    }

    handler.on_delete(&owner, &ctx).await;
    handler.update_status(&mut peer, &ctx, &[]);
    let status = peer.status.as_ref().unwrap();
    assert!(!status
        .conditions
        .iter()
        .flatten()
        .any(|c| c.type_ == "ListenersNotValid"));
    for condition in status
        .conditions
        .iter()
        .flatten()
        .chain(status.listeners.as_ref().unwrap()[0].conditions.iter())
    {
        assert_eq!(
            condition.last_transition_time == old,
            condition.type_ == "ResolvedRefs",
            "{condition:?}"
        );
    }
}

#[tokio::test]
async fn conflict_diagnostics_bound_complete_status_for_maximum_listener_names() {
    use edgion_resources::resources::gateway::MAX_GATEWAY_LISTENERS;
    let make = |name: &str, protocol, mixed| {
        let mut gateway = protocol_gateway(name, &[protocol; MAX_GATEWAY_LISTENERS]);
        let listeners = gateway.spec.listeners.as_mut().unwrap();
        if mixed {
            listeners[0] = protocol_gateway("tcp", &["TCP"]).spec.listeners.unwrap().remove(0);
        }
        for (index, listener) in listeners.iter_mut().enumerate() {
            listener.name = format!(
                "{index:02}{}.{}.{}.{}",
                "a".repeat(61),
                "b".repeat(63),
                "c".repeat(63),
                "d".repeat(61)
            );
            assert_eq!(listener.name.len(), 253);
        }
        gateway
    };
    for (shared, proxy) in [(false, false), (true, false), (false, true)] {
        let runtime = shared_listener_runtime().await;
        let processor = ResourceProcessor::new(
            "Gateway",
            16,
            Arc::new(GatewayHandler::new(None, None)),
            runtime.clone(),
        );
        if proxy {
            let mut peer = protocol_gateway("proxy", &["HTTP", "TCP"]);
            peer.metadata.annotations =
                make_proxy_protocol_gateway(r#"{"source":"inline","config":{"mode":"required"}}"#)
                    .metadata
                    .annotations;
            processor.on_init_apply(peer, None).await;
        }
        let (mut target, omitted) = if shared {
            processor.on_init_apply(make("owner", "HTTP", false), None).await;
            (make("target", "TLS", false), 60)
        } else {
            (make("target", "HTTP", true), 59)
        };
        let mut previous = BTreeMap::new();
        for _ in 0..2 {
            processor.on_init_apply(target.clone(), None).await;
            let gateway = processor.get("test/target").unwrap();
            let status = gateway.status.as_ref().unwrap();
            let patch = serde_json::json!({"metadata":{"resourceVersion":"1"}, "status":status});
            assert!(serde_json::to_vec(&patch).unwrap().len() < 512 * 1024);
            target.status = Some(status.clone());
            assert!(serde_json::to_vec(&target).unwrap().len() < 512 * 1024);
            let listeners = status.listeners.as_ref().unwrap();
            assert_eq!(listeners.len(), MAX_GATEWAY_LISTENERS);
            let conditions = status.conditions.as_ref().unwrap();
            for condition in conditions.iter().chain(listeners.iter().flat_map(|l| &l.conditions)) {
                assert!(condition.message.chars().count() <= 32_768, "{}", condition.type_);
            }
            let aggregate = conditions.iter().find(|c| c.type_ == "ListenersNotValid").unwrap();
            assert_eq!(
                aggregate.message.matches("omitted listeners: 60").count(),
                if proxy { 2 } else { 1 }
            );
            if proxy {
                assert_eq!(aggregate.reason, "ProxyProtocolPolicyConflict");
            }
            for listener in listeners {
                let conflict = listener.conditions.iter().find(|c| c.type_ == "Conflicted").unwrap();
                assert_eq!(
                    conflict.reason,
                    if proxy {
                        "ProxyProtocolPolicyConflict"
                    } else {
                        "ProtocolConflict"
                    }
                );
                assert_eq!(conflict.status, "True");
                assert!(conflict.message.contains(&format!("omitted listeners: {omitted}")));
                if let Some(first) = previous.insert(listener.name.clone(), conflict.message.clone()) {
                    assert_eq!(conflict.message, first);
                }
            }
            target.spec.listeners.as_mut().unwrap().reverse();
        }
    }
}

#[tokio::test]
async fn inherited_bind_does_not_claim_the_explicit_ipv4_wildcard() {
    use edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP;
    for reverse in [false, true] {
        let runtime = shared_listener_runtime().await;
        let processor = ResourceProcessor::new(
            "Gateway",
            16,
            Arc::new(GatewayHandler::new(None, None)),
            runtime.clone(),
        );
        let mut stream = protocol_gateway("stream", &["TCP"]);
        stream.metadata.annotations = Some(BTreeMap::from([(LOCAL_BIND_IP.into(), "0.0.0.0".into())]));
        let mut pair = [stream, protocol_gateway("web", &["HTTP"])];
        if reverse {
            pair.reverse();
        }
        for gateway in pair {
            processor.on_init_apply(gateway, None).await;
        }
        for name in ["stream", "web"] {
            assert_protocol_admission(&processor.get(&format!("test/{name}")).unwrap(), &[true]);
        }
        assert_eq!(runtime.listener_port_manager.shared_stats().groups, 2);
        let mut another = protocol_gateway("another", &["HTTP"]);
        another.metadata.annotations = Some(BTreeMap::from([(LOCAL_BIND_IP.into(), "0.0.0.0".into())]));
        processor.on_init_apply(another, None).await;
        assert_protocol_admission(&processor.get("test/another").unwrap(), &[false]);
    }
}

async fn drain_shared_gateways(processor: &ResourceProcessor<Gateway>, inputs: &HashMap<&str, Gateway>) {
    let queue = processor.workqueue();
    let mut processed = 0;
    while queue.backlog() != 0 {
        processed += 1;
        assert!(processed <= 12, "shared membership never settled");
        let item = tokio::time::timeout(std::time::Duration::from_secs(2), queue.dequeue())
            .await
            .unwrap()
            .unwrap();
        processor
            .process_work_item(
                &item.key,
                inputs.get(item.key.as_str()).cloned(),
                None,
                item.trigger_chain,
            )
            .await;
        queue.done(&item.key);
    }
}

#[tokio::test]
async fn shared_indistinguishable_listeners_reject_all_then_restore_the_survivor() {
    for protocol in ["UDP", "TLS", "HTTP", "HTTPS"] {
        for order in [["test/a", "test/b"], ["test/b", "test/a"]] {
            let runtime = shared_listener_runtime().await;
            let processor = Arc::new(ResourceProcessor::new(
                "Gateway",
                16,
                Arc::new(GatewayHandler::new(None, None)),
                runtime.clone(),
            ));
            runtime.processor_registry.register(processor.clone());
            let sibling = if protocol == "UDP" { "TCP" } else { "UDP" };
            let mut inputs = HashMap::from([
                ("test/a", protocol_gateway("a", &[protocol, sibling])),
                ("test/b", protocol_gateway("b", &[protocol])),
            ]);
            for key in order {
                processor.on_init_apply(inputs[key].clone(), None).await;
            }
            processor.on_init_done();
            drain_shared_gateways(&processor, &inputs).await;
            assert_listener_admission(&processor.get("test/a").unwrap(), &[false, true], "ListenerConflict");
            assert_listener_admission(&processor.get("test/b").unwrap(), &[false], "ListenerConflict");
            let listener = &mut inputs.get_mut("test/b").unwrap().spec.listeners.as_mut().unwrap()[0];
            if protocol == "UDP" {
                listener.port += 1;
            } else {
                listener.hostname = Some("other.example.com".into());
            }
            processor.on_event_key("test/b".into()).await;
            drain_shared_gateways(&processor, &inputs).await;
            assert_protocol_admission(&processor.get("test/a").unwrap(), &[true, true]);
            assert_protocol_admission(&processor.get("test/b").unwrap(), &[true]);
        }
    }
}

#[tokio::test]
async fn duplicate_survivor_waits_for_policy_admission_in_both_replay_orders() {
    use edgion_resources::constants::annotations::edgion::{ENABLE_HTTP2, HTTP_TO_HTTPS_REDIRECT};

    for (annotation, value) in [(ENABLE_HTTP2, "false"), (HTTP_TO_HTTPS_REDIRECT, "true")] {
        for replay_first in [false, true] {
            let runtime = shared_listener_runtime().await;
            let processor = Arc::new(ResourceProcessor::new(
                "Gateway",
                16,
                Arc::new(GatewayHandler::new(None, None)),
                runtime.clone(),
            ));
            runtime.processor_registry.register(processor.clone());
            let mut c = protocol_gateway("c", &["HTTP"]);
            c.spec.listeners.as_mut().unwrap()[0].hostname = Some("healthy.example.com".into());
            let mut a = protocol_gateway("a", &["HTTP"]);
            a.metadata.annotations = Some([(annotation.into(), value.into())].into());
            let mut b = a.clone();
            b.metadata.name = Some("b".into());
            let mut inputs = HashMap::from([("test/c", c), ("test/a", a), ("test/b", b)]);
            for key in ["test/c", "test/a", "test/b"] {
                processor.on_init_apply(inputs[key].clone(), None).await;
            }
            processor.on_init_done();
            drain_shared_gateways(&processor, &inputs).await;
            for key in ["test/a", "test/b"] {
                assert_listener_admission(&processor.get(key).unwrap(), &[false], "ListenerConflict");
            }
            assert_protocol_admission(&processor.get("test/c").unwrap(), &[true]);
            inputs.remove("test/b");
            processor.on_event_key("test/b".into()).await;
            // Queue C behind the deletion, ahead of A's dependency requeue.
            if replay_first {
                processor.on_event_key("test/c".into()).await;
            }
            for replay in [false, true] {
                if replay {
                    processor.on_event_key("test/c".into()).await;
                    processor.on_event_key("test/a".into()).await;
                }
                drain_shared_gateways(&processor, &inputs).await;
                assert_protocol_admission(&processor.get("test/c").unwrap(), &[true]);
                let survivor = processor.get("test/a").unwrap();
                let listener = &survivor
                    .spec
                    .current_status
                    .as_ref()
                    .unwrap()
                    .listeners
                    .as_ref()
                    .unwrap()[0];
                assert!(listener.conditions.iter().any(|condition| condition.type_ == "Accepted"
                    && condition.status == "False"
                    && condition.reason == "SharedListenerPolicyConflict"));
            }
            if replay_first {
                inputs.remove("test/c");
                processor.on_event_key("test/c".into()).await;
            } else {
                inputs.get_mut("test/a").unwrap().metadata.annotations = None;
                processor.on_event_key("test/a".into()).await;
            }
            drain_shared_gateways(&processor, &inputs).await;
            assert_protocol_admission(&processor.get("test/a").unwrap(), &[true]);
            assert!(processor.workqueue().is_empty());
        }
    }
}

#[tokio::test]
async fn shared_tcp_conflicts_converge_across_all_serve_controllers() {
    use crate::conf_mgr::sync_runtime::resource_processor::status_diff::status_semantically_changed;

    let mut c = protocol_gateway("c", &["HTTP", "TCP"]);
    c.spec.listeners.as_mut().unwrap()[0].port = 8080;
    let mut inputs = HashMap::from([
        ("test/c", c),
        ("test/a", protocol_gateway("a", &["TCP"])),
        ("test/b", protocol_gateway("b", &["TCP", "UDP"])),
    ]);
    let mut replicas = Vec::new();
    for order in [["test/c", "test/a", "test/b"], ["test/c", "test/b", "test/a"]] {
        let runtime = shared_listener_runtime().await;
        let processor = Arc::new(ResourceProcessor::new(
            "Gateway",
            16,
            Arc::new(GatewayHandler::new(None, None)),
            runtime.clone(),
        ));
        runtime.processor_registry.register(processor.clone());
        for key in order {
            processor.on_init_apply(inputs[key].clone(), None).await;
        }
        processor.on_init_done();
        drain_shared_gateways(&processor, &inputs).await;
        assert_listener_admission(&processor.get("test/c").unwrap(), &[true, false], "ListenerConflict");
        assert_listener_admission(&processor.get("test/a").unwrap(), &[false], "ListenerConflict");
        assert_listener_admission(&processor.get("test/b").unwrap(), &[false, true], "ListenerConflict");
        replicas.push(processor);
    }

    // C keeps its HTTP service. Neither remaining TCP declaration may serve.
    inputs.get_mut("test/c").unwrap().spec.listeners.as_mut().unwrap().pop();
    for replica in &replicas {
        replica.on_event_key("test/c".into()).await;
        drain_shared_gateways(replica, &inputs).await;
        assert_protocol_admission(&replica.get("test/c").unwrap(), &[true]);
        assert_listener_admission(&replica.get("test/a").unwrap(), &[false], "ListenerConflict");
        assert_listener_admission(&replica.get("test/b").unwrap(), &[false, true], "ListenerConflict");
    }

    // Only one worker observes A's temporary native conflict. Its peer coalesces recovery.
    let a = inputs
        .insert("test/a", protocol_gateway("a", &["TCP", "HTTP"]))
        .unwrap();
    for replica in &replicas {
        replica.on_event_key("test/a".into()).await;
    }
    drain_shared_gateways(&replicas[0], &inputs).await;
    assert_protocol_admission(&replicas[0].get("test/a").unwrap(), &[false, false]);
    assert_protocol_admission(&replicas[0].get("test/b").unwrap(), &[true, true]);
    inputs.insert("test/a", a);
    for replica in &replicas {
        replica.on_event_key("test/a".into()).await;
        drain_shared_gateways(replica, &inputs).await;
        assert_listener_admission(&replica.get("test/a").unwrap(), &[false], "ListenerConflict");
        assert_listener_admission(&replica.get("test/b").unwrap(), &[false, true], "ListenerConflict");
    }

    // Compare live projections before and after replaying the leader's persisted status.
    for (key, input) in &mut inputs {
        let leader = replicas[0].get(key).unwrap();
        let follower = replicas[1].get(key).unwrap();
        assert!(!status_semantically_changed(
            "Gateway",
            &serde_json::to_string(&leader.spec.current_status).unwrap(),
            &serde_json::to_string(&follower.spec.current_status).unwrap(),
            Some("test"),
        ));
        input.status = leader.status;
    }
    for (index, replica) in replicas.iter().enumerate() {
        let mut keys = ["test/a", "test/b", "test/c"];
        if index == 1 {
            keys.reverse();
        }
        for key in keys {
            replica.on_event_key(key.into()).await;
        }
        drain_shared_gateways(replica, &inputs).await;
        for (key, input) in &inputs {
            assert!(!status_semantically_changed(
                "Gateway",
                &serde_json::to_string(&input.status).unwrap(),
                &serde_json::to_string(&replica.get(key).unwrap().spec.current_status).unwrap(),
                Some("test"),
            ));
        }
    }

    inputs.remove("test/b");
    for replica in &replicas {
        replica.on_event_key("test/b".into()).await;
        drain_shared_gateways(replica, &inputs).await;
        assert_protocol_admission(&replica.get("test/a").unwrap(), &[true]);
    }
}

#[tokio::test]
async fn shared_tcp_admission_preserves_separate_binds_and_dedicated_instances() {
    use edgion_resources::constants::annotations::edgion::{DEDICATED_GATEWAY_INSTANCE, LOCAL_BIND_IP};
    use edgion_resources::resources::gateway::gateway_listener_is_explicitly_ineligible;
    use edgion_resources::ResourceMeta;
    for reverse in [false, true] {
        let runtime = shared_listener_runtime().await;
        let processor = ResourceProcessor::new("Gateway", 16, Arc::new(GatewayHandler::new(None, None)), runtime);
        let annotated = |name, key: &str, value: &str| {
            let mut gateway = protocol_gateway(name, &["TCP"]);
            gateway.metadata.annotations = Some(BTreeMap::from([(key.into(), value.into())]));
            gateway
        };
        let mut pair = [
            protocol_gateway("inherited", &["TCP"]),
            annotated("wildcard", LOCAL_BIND_IP, "0.0.0.0"),
        ];
        if reverse {
            pair.reverse();
        }
        // Startup must still see both representations to reject an ambiguous bind.
        for gateway in pair {
            let key = gateway.key_name();
            processor.on_init_apply(gateway, None).await;
            assert_protocol_admission(&processor.get(&key).unwrap(), &[true]);
        }
        processor
            .on_init_apply(annotated("duplicate", LOCAL_BIND_IP, "0.0.0.0"), None)
            .await;
        assert_listener_admission(&processor.get("test/duplicate").unwrap(), &[false], "ListenerConflict");
        let mut other_port = protocol_gateway("other-port", &["TCP"]);
        other_port.spec.listeners.as_mut().unwrap()[0].port += 1;
        for gateway in [
            other_port,
            annotated("other", LOCAL_BIND_IP, "192.0.2.1"),
            annotated("dedicated", DEDICATED_GATEWAY_INSTANCE, "true"),
        ] {
            let key = gateway.key_name();
            processor.on_init_apply(gateway, None).await;
            assert!(!gateway_listener_is_explicitly_ineligible(
                &processor.get(&key).unwrap(),
                "entry-0"
            ));
        }
    }
}

#[tokio::test]
async fn shared_protocol_conflicts_recover_after_owner_withdrawal() {
    use std::time::Duration;
    for (first, second) in [("TCP", "HTTP"), ("HTTP", "HTTPS"), ("TLS", "HTTPS"), ("HTTPS", "TLS")] {
        let runtime = shared_listener_runtime().await;
        let processor = Arc::new(ResourceProcessor::new(
            "Gateway",
            16,
            Arc::new(GatewayHandler::new(None, None)),
            runtime.clone(),
        ));
        runtime.processor_registry.register(processor.clone());
        let peer = protocol_gateway("peer", &[second, "UDP"]);
        processor.on_init_apply(protocol_gateway("owner", &[first]), None).await;
        processor.on_init_apply(peer.clone(), None).await;
        processor.on_init_done();
        assert_protocol_admission(&processor.get("test/owner").unwrap(), &[true]);
        let rejected = processor.get("test/peer").unwrap();
        assert_protocol_admission(&rejected, &[false, true]);
        if second == "HTTPS" {
            let tls = rejected.spec.listeners.as_ref().unwrap()[0].tls.as_ref().unwrap();
            assert_eq!(
                tls.frontend_matcher_eligibility,
                Some(FrontendMatcherEligibility::StrictReject)
            );
        }
        assert_eq!(runtime.listener_port_manager.shared_stats().blocker_references, 1);

        let queue = processor.workqueue();
        processor.on_event_key("test/owner".into()).await;
        for (key, value) in [("test/owner", None), ("test/peer", Some(peer))] {
            let item = tokio::time::timeout(Duration::from_secs(2), queue.dequeue())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.key, key);
            processor
                .process_work_item(&item.key, value, None, item.trigger_chain)
                .await;
            queue.done(&item.key);
        }
        assert_protocol_admission(&processor.get("test/peer").unwrap(), &[true, true]);
        assert_eq!(runtime.listener_port_manager.shared_stats().blocker_references, 0);
        assert!(queue.is_empty());
    }
}

#[tokio::test]
async fn shared_http_admission_preserves_partial_listeners_and_native_status_contract() {
    let runtime = shared_listener_runtime().await;
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let handler = GatewayHandler::new(None, None);
    let document = |name: &str, redirect: bool, sibling: bool| {
        let mut gateway: Gateway = serde_json::from_value(serde_json::json!({"metadata":{"name":name,"namespace":"test","annotations":{"edgion.io/http-to-https-redirect":redirect.to_string()}},"spec":{"gatewayClassName":"shared","listeners":[{"name":"http","port":8080,"protocol":"HTTP","hostname":format!("{name}.example.com")} ]}})).unwrap();
        if sibling {
            let mut listener = gateway.spec.listeners.as_ref().unwrap()[0].clone();
            listener.name = "healthy".into();
            listener.port = 8081;
            gateway.spec.listeners.as_mut().unwrap().push(listener);
        }
        gateway
    };
    let ProcessResult::Continue(mut incumbent) = handler.parse(document("a", false, false), &ctx).await else {
        panic!("native parse failed");
    };
    handler.update_status(&mut incumbent, &ctx, &[]);
    let ProcessResult::Continue(mut partial) = handler.parse(document("b", true, true), &ctx).await else {
        panic!("native parse failed");
    };
    handler.update_status(&mut partial, &ctx, &[]);
    let statuses = partial.status.as_ref().unwrap().listeners.as_ref().unwrap();
    assert!(statuses[0]
        .conditions
        .iter()
        .any(|condition| condition.type_ == "Accepted"
            && condition.status == "False"
            && condition.reason == "SharedListenerPolicyConflict"
            && condition.message.contains("test/a")));
    assert!(statuses[1]
        .conditions
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "True"));
    assert!(partial
        .status
        .as_ref()
        .unwrap()
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "True"));
    let ProcessResult::Continue(mut rejected) = handler.parse(document("b", true, false), &ctx).await else {
        panic!("native parse failed");
    };
    handler.update_status(&mut rejected, &ctx, &[]);
    assert!(rejected
        .status
        .as_ref()
        .unwrap()
        .conditions
        .as_ref()
        .unwrap()
        .iter()
        .any(|condition| condition.type_ == "Programmed" && condition.status == "False"));
    handler.on_delete(&incumbent, &ctx).await;
    handler.update_status(&mut rejected, &ctx, &[]);
    assert!(rejected.status.as_ref().unwrap().listeners.as_ref().unwrap()[0]
        .conditions
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "True"));
}

#[tokio::test]
async fn late_config_keeps_admission_pending_until_each_gateway_has_reconciled() {
    use super::super::{EdgionGatewayConfigHandler, GatewayClassHandler, GatewayClassOwnership};
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, RawStore};
    use edgion_resources::{EdgionGatewayConfig, GatewayClass};
    let runtime = Arc::new(ControllerRuntime::default());
    let classes = Arc::new(ResourceProcessor::<GatewayClass>::new(
        "GatewayClass",
        16,
        Arc::new(GatewayClassHandler::new(GatewayClassOwnership::new(
            "edgion.io/gateway-controller".into(),
        ))),
        runtime.clone(),
    ));
    let configs = Arc::new(ResourceProcessor::new(
        "EdgionGatewayConfig",
        16,
        Arc::new(EdgionGatewayConfigHandler::default()),
        runtime.clone(),
    ));
    let gateways = Arc::new(ResourceProcessor::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    gateways.set_raw_store(raw.clone());
    runtime.processor_registry.register(classes.clone());
    runtime.processor_registry.register(configs.clone());
    runtime.processor_registry.register(gateways.clone());
    classes
        .on_init_apply(
            serde_json::from_value(serde_json::json!({
                "metadata":{"name":"shared"},
                "spec":{"controllerName":"edgion.io/gateway-controller",
                    "parametersRef":{"group":"edgion.io","kind":"EdgionGatewayConfig","name":"late"}}
            }))
            .unwrap(),
            None,
        )
        .await;
    for (name, protocol) in [("web", "HTTP"), ("stream", "TCP")] {
        let gateway = protocol_gateway(name, &[protocol]);
        raw.upsert(format!("test/{name}"), Arc::new(gateway.clone()));
        gateways.on_init_apply(gateway, None).await;
    }
    configs
        .on_init_apply(EdgionGatewayConfig::new("late", Default::default()), None)
        .await;
    let pending = || {
        gateways
            .list()
            .iter()
            .filter(|g| g.spec.shared_listener_admission_pending)
            .count()
    };
    assert_eq!(pending(), 2);
    for remaining in [1, 0] {
        let item = tokio::time::timeout(std::time::Duration::from_secs(2), gateways.workqueue().dequeue())
            .await
            .unwrap()
            .unwrap();
        let mut source = (*raw.get(&item.key).unwrap()).clone();
        source.spec.shared_listener_admission_pending = true;
        gateways
            .process_work_item(&item.key, Some(source), None, item.trigger_chain.clone())
            .await;
        gateways.workqueue().done(&item.key);
        assert_eq!(pending(), remaining);
        assert_protocol_admission(&gateways.get(&item.key).unwrap(), &[remaining == 1]);
    }
}

#[tokio::test]
async fn shared_admission_ignores_unconstructible_class_and_recovers_through_published_config_queues() {
    use super::super::{EdgionGatewayConfigHandler, GatewayClassHandler, GatewayClassOwnership};
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, RawStore};
    use edgion_resources::{EdgionGatewayConfig, GatewayClass};
    use std::time::Duration;
    let runtime = Arc::new(ControllerRuntime::default());
    let classes = Arc::new(ResourceProcessor::<GatewayClass>::new(
        "GatewayClass",
        16,
        Arc::new(GatewayClassHandler::new(GatewayClassOwnership::new(
            "edgion.io/gateway-controller".into(),
        ))),
        runtime.clone(),
    ));
    let class_raw = Arc::new(LocalRawStore::new());
    classes.set_raw_store(class_raw.clone());
    runtime.processor_registry.register(classes.clone());
    let gateways = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    let gateway_raw = Arc::new(LocalRawStore::new());
    gateways.set_raw_store(gateway_raw.clone());
    runtime.processor_registry.register(gateways.clone());
    let configs = Arc::new(ResourceProcessor::<EdgionGatewayConfig>::new(
        "EdgionGatewayConfig",
        16,
        Arc::new(EdgionGatewayConfigHandler::default()),
        runtime.clone(),
    ));
    let config_raw = Arc::new(LocalRawStore::new());
    configs.set_raw_store(config_raw.clone());
    runtime.processor_registry.register(configs.clone());
    for (name, parameters) in [
        (
            "pending",
            serde_json::json!({"group":"edgion.io","kind":"EdgionGatewayConfig","name":"missing"}),
        ),
        ("healthy", serde_json::Value::Null),
    ] {
        let class: GatewayClass = serde_json::from_value(serde_json::json!({"metadata":{"name":name},"spec":{"controllerName":"edgion.io/gateway-controller","parametersRef":parameters}})).unwrap();
        class_raw.upsert(name.into(), Arc::new(class.clone()));
        classes.on_init_apply(class, None).await;
    }
    for (name, enabled) in [("pending", false), ("healthy", false)] {
        let gateway: Gateway = serde_json::from_value(serde_json::json!({"metadata":{"name":name,"namespace":"test","annotations":{"edgion.io/enable-http2":enabled.to_string()}},"spec":{"gatewayClassName":name,"listeners":[{"name":"http","protocol":"HTTP","port":8080,"hostname":format!("{name}.example.com")}]}})).unwrap();
        gateway_raw.upsert(format!("test/{name}"), Arc::new(gateway.clone()));
        gateways.on_init_apply(gateway, None).await;
    }
    let is_accepted = |name: &str| {
        gateways
            .get(&format!("test/{name}"))
            .unwrap()
            .status
            .unwrap()
            .listeners
            .unwrap()[0]
            .conditions
            .iter()
            .any(|condition| condition.type_ == "Accepted" && condition.status == "True")
    };
    assert!(is_accepted("healthy"));
    assert_eq!(runtime.listener_port_manager.shared_stats().members, 1);
    let config = EdgionGatewayConfig::new("missing", Default::default());
    config_raw.upsert("missing".into(), Arc::new(config.clone()));
    // The raw generation alone cannot grant shared contribution authority.
    assert!(super::shared_gateway_config_target(&gateway_raw.get("test/pending").unwrap(), &runtime).is_none());
    let drain_dependents = || async {
        {
            let item = tokio::time::timeout(Duration::from_secs(2), classes.workqueue().dequeue())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.key, "pending");
            classes
                .process_work_item(
                    &item.key,
                    class_raw.get(&item.key).map(|class| (*class).clone()),
                    None,
                    item.trigger_chain.clone(),
                )
                .await;
            classes.workqueue().done(&item.key);
        }
        {
            let item = tokio::time::timeout(Duration::from_secs(2), gateways.workqueue().dequeue())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(item.key, "test/pending");
            gateways
                .process_work_item(
                    &item.key,
                    gateway_raw.get(&item.key).map(|gateway| (*gateway).clone()),
                    None,
                    item.trigger_chain.clone(),
                )
                .await;
            gateways.workqueue().done(&item.key);
        }
    };
    configs.on_event_key("missing".into()).await;
    let item = configs.workqueue().dequeue().await.unwrap();
    configs
        .process_work_item(&item.key, Some(config), None, item.trigger_chain.clone())
        .await;
    configs.workqueue().done(&item.key);
    assert!(configs.get("missing").is_some());
    drain_dependents().await;
    assert!(is_accepted("healthy"));
    assert!(
        !is_accepted("pending"),
        "newly constructible owner cannot preempt the running peer"
    );
    assert_eq!(runtime.listener_port_manager.shared_stats().blocker_references, 1);
    let status = gateways.get("test/pending").unwrap().status.unwrap();
    assert!(status.listeners.unwrap()[0]
        .conditions
        .iter()
        .any(|c| c.type_ == "Accepted"
            && c.reason == "SharedListenerPolicyConflict"
            && c.message.contains("GatewayClass.spec.parametersRef")));
    // The class worker coalesces A -> B -> A while the published A disappears.
    let published = class_raw.get("pending").unwrap();
    let mut intermediate = (*published).clone();
    intermediate.spec.parameters_ref.as_mut().unwrap().name = "other".into();
    class_raw.upsert("pending".into(), Arc::new(intermediate));
    classes.on_event_key("pending".into()).await;
    config_raw.remove("missing");
    configs.on_event_key("missing".into()).await;
    let item = configs.workqueue().dequeue().await.unwrap();
    configs
        .process_work_item(&item.key, None, None, item.trigger_chain.clone())
        .await;
    configs.workqueue().done(&item.key);
    assert!(configs.get("missing").is_none());
    class_raw.upsert("pending".into(), published);
    classes.on_event_key("pending".into()).await;
    drain_dependents().await;
    assert!(is_accepted("healthy"));
    assert_eq!(runtime.listener_port_manager.shared_stats().blocker_references, 0);
    assert!(super::shared_gateway_config_target(&gateway_raw.get("test/pending").unwrap(), &runtime).is_none());
    // Conditions are not a generic Ready prerequisite; only class/target shape
    // and the published constructor inputs above establish constructibility.
}

fn backend_client_identity_secret(namespace: &str, name: &str, data: &[(&str, Vec<u8>)]) -> Secret {
    Secret {
        metadata: kube::api::ObjectMeta {
            namespace: Some(namespace.to_string()),
            name: Some(name.to_string()),
            ..Default::default()
        },
        type_: Some("kubernetes.io/tls".to_string()),
        data: Some(
            data.iter()
                .map(|(key, value)| (key.to_string(), ByteString(value.clone())))
                .collect(),
        ),
        ..Default::default()
    }
}

fn backend_client_identity_pem_pair() -> (Vec<u8>, Vec<u8>) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["gateway-client.example.com".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    (cert.pem().into_bytes(), key.serialize_pem().into_bytes())
}

/// Process one Gateway generation through parse + update_status and return the
/// Gateway-level ResolvedRefs condition.
async fn gateway_backend_client_resolved_refs(
    runtime: &Arc<ControllerRuntime>,
    reference: serde_json::Value,
) -> edgion_resources::resources::common::Condition {
    let ctx = HandlerContext::new(None, None, Default::default(), 5, 20, runtime.clone());
    let gateway: Gateway = serde_json::from_value(serde_json::json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
        "metadata": {"name": "edge", "namespace": "gw-ns", "generation": 3},
        "spec": {"gatewayClassName": "test",
            "listeners": [{"name": "http", "port": 80, "protocol": "HTTP"}],
            "tls": {"backend": {"clientCertificateRef": reference}}}
    }))
    .unwrap();
    let handler = GatewayHandler::new(None, None);
    let errors = handler.validate(&gateway, &ctx);
    let ProcessResult::Continue(mut gateway) = handler.parse(gateway, &ctx).await else {
        panic!("Gateway parse must retain the object for status reporting");
    };
    handler.update_status(&mut gateway, &ctx, &errors);
    gateway
        .status
        .unwrap()
        .conditions
        .unwrap()
        .into_iter()
        .find(|condition| condition.type_ == "ResolvedRefs")
        .expect("Gateway-level ResolvedRefs condition")
}

#[tokio::test]
async fn backend_client_certificate_cross_namespace_grant_drives_gateway_resolved_refs() {
    let runtime = Arc::new(ControllerRuntime::default());
    let cert = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../edgion-common/tests/fixtures/gateway-client-cert.pem"
    ))
    .to_vec();
    let key = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../edgion-common/tests/fixtures/gateway-client-ec.pem"
    ))
    .to_vec();
    runtime.secret_store.update(
        HashMap::from([(
            "certs/client".to_string(),
            backend_client_identity_secret("certs", "client", &[("tls.crt", cert), ("tls.key", key)]),
        )]),
        &HashSet::new(),
    );
    let reference = serde_json::json!({"name": "client", "namespace": "certs"});

    let denied = gateway_backend_client_resolved_refs(&runtime, reference.clone()).await;
    assert_eq!(denied.status, "False");
    assert_eq!(denied.reason, "RefNotPermitted");
    assert!(denied.message.contains("certs/client"), "{}", denied.message);

    runtime.ref_grant_store.upsert(
        "certs/allow".into(),
        Arc::new(
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": "allow", "namespace": "certs"},
                "spec": {"from": [{"group": "gateway.networking.k8s.io", "kind": "Gateway", "namespace": "gw-ns"}],
                         "to": [{"group": "", "kind": "Secret", "name": "client"}]}
            }))
            .unwrap(),
        ),
    );
    let granted = gateway_backend_client_resolved_refs(&runtime, reference.clone()).await;
    assert_eq!(granted.status, "True", "{}", granted.message);
    assert_eq!(granted.reason, "ResolvedRefs");

    runtime.ref_grant_store.remove("certs/allow");
    let revoked = gateway_backend_client_resolved_refs(&runtime, reference).await;
    assert_eq!(revoked.status, "False");
    assert_eq!(revoked.reason, "RefNotPermitted");
}

#[tokio::test]
async fn backend_client_certificate_unresolvable_misconfigured_or_unusable_sets_resolved_refs_false() {
    let runtime = Arc::new(ControllerRuntime::default());
    let (cert, key) = backend_client_identity_pem_pair();
    let (_, other_key) = backend_client_identity_pem_pair();
    runtime.secret_store.update(
        HashMap::from([
            (
                "gw-ns/no-key".to_string(),
                backend_client_identity_secret("gw-ns", "no-key", &[("tls.crt", cert.clone())]),
            ),
            (
                "gw-ns/garbage".to_string(),
                backend_client_identity_secret(
                    "gw-ns",
                    "garbage",
                    &[("tls.crt", b"not a certificate".to_vec()), ("tls.key", key.clone())],
                ),
            ),
            (
                "gw-ns/mismatched".to_string(),
                backend_client_identity_secret(
                    "gw-ns",
                    "mismatched",
                    &[("tls.crt", cert.clone()), ("tls.key", other_key)],
                ),
            ),
            (
                "gw-ns/valid".to_string(),
                backend_client_identity_secret("gw-ns", "valid", &[("tls.crt", cert), ("tls.key", key)]),
            ),
        ]),
        &HashSet::new(),
    );

    // Nonexistent, unsupported or malformed references use the standard reason;
    // a key that does not match its certificate uses the implementation-specific one.
    for (reference, reason, detail) in [
        (
            serde_json::json!({"name": "absent"}),
            "InvalidClientCertificateRef",
            "gw-ns/absent: Secret not found",
        ),
        (
            serde_json::json!({"name": "no-key"}),
            "InvalidClientCertificateRef",
            "gw-ns/no-key: missing required keys",
        ),
        (
            serde_json::json!({"name": "valid", "group": "core"}),
            "InvalidClientCertificateRef",
            "gw-ns/valid: invalid reference: ",
        ),
        (
            serde_json::json!({"name": "valid", "kind": "ConfigMap"}),
            "InvalidClientCertificateRef",
            "gw-ns/valid: invalid reference: ",
        ),
        (
            serde_json::json!({"name": "garbage"}),
            "InvalidClientCertificateRef",
            "gw-ns/garbage: invalid certificate PEM data",
        ),
        (
            serde_json::json!({"name": "mismatched"}),
            "InvalidCertificate",
            "gw-ns/mismatched: ",
        ),
    ] {
        let condition = gateway_backend_client_resolved_refs(&runtime, reference.clone()).await;
        assert_eq!(condition.status, "False", "{reference}: {}", condition.message);
        assert_eq!(condition.reason, reason, "{reference}: {}", condition.message);
        assert!(condition.message.contains(detail), "{reference}: {}", condition.message);
    }

    let valid = gateway_backend_client_resolved_refs(&runtime, serde_json::json!({"name": "valid"})).await;
    assert_eq!(valid.status, "True", "{}", valid.message);
    assert_eq!(valid.reason, "ResolvedRefs");
}

#[test]
fn backend_client_certificate_reason_outranks_extension_errors_in_one_condition() {
    use edgion_resources::resources::gateway::ClientCertificateResolutionError;
    use edgion_resources::resources::refs::ReferenceError;

    for (error, expected_reason, detail) in [
        (
            ClientCertificateResolutionError::RefNotPermitted,
            "RefNotPermitted",
            "is not permitted by any ReferenceGrant",
        ),
        (
            ClientCertificateResolutionError::InvalidReference(ReferenceError::UnsupportedTarget),
            "InvalidClientCertificateRef",
            "invalid reference: unsupported reference target",
        ),
    ] {
        let runtime = Arc::new(ControllerRuntime::default());
        let ctx = proxy_protocol_test_context(runtime);
        let mut gateway = make_proxy_protocol_gateway(r#"{"source":"resourceRef","resourceRef":{"name":"missing"}}"#);
        gateway.spec.resolved_inbound_proxy_protocol = ResolvedInboundProxyProtocol::Invalid {
            code: ProxyProtocolConfigErrorCode::ReferenceNotFound,
            listener_names: vec!["http".to_string()],
            reference: Some(
                edgion_resources::resources::proxy_protocol::BoundedProxyProtocolReferenceIdentity::new(
                    "default".to_string(),
                    "missing".to_string(),
                )
                .unwrap(),
            ),
        };
        gateway
            .metadata
            .annotations
            .get_or_insert_with(Default::default)
            .insert("edgion.io/edgion-plugins".into(), "missing-plugin".into());
        gateway.spec.tls = Some(GatewaySpecTLS {
            backend: Some(GatewayBackendTLS {
                client_certificate_ref: Some(SecretObjectReference {
                    group: None,
                    kind: None,
                    name: "client".to_string(),
                    namespace: Some("certs".to_string()),
                }),
                resolved_client_certificate: None,
                resolved_client_certificate_error: Some(error),
            }),
            frontend: None,
        });

        GatewayHandler::new(None, None).update_status(&mut gateway, &ctx, &[]);
        let conditions = gateway.status.unwrap().conditions.unwrap();
        let resolved: Vec<_> = conditions
            .iter()
            .filter(|condition| condition.type_ == "ResolvedRefs")
            .collect();
        assert_eq!(resolved.len(), 1, "one merged Gateway-level ResolvedRefs condition");
        assert!(
            resolved[0]
                .message
                .contains("EdgionPlugins not found: default/missing-plugin"),
            "{}",
            resolved[0].message
        );
        assert_eq!(resolved[0].status, "False");
        assert_eq!(resolved[0].reason, expected_reason, "{}", resolved[0].message);
        assert!(
            resolved[0].message.contains(detail) && resolved[0].message.contains("certs/client"),
            "{}",
            resolved[0].message
        );
        assert!(
            resolved[0].message.contains("default/missing"),
            "PROXY reference error must stay in the merged message: {}",
            resolved[0].message
        );
    }
}

#[test]
fn tls_keypair_secret_check_classifies_and_orders_problems() {
    use super::{check_tls_keypair_secret, TlsKeypairSecretProblem};

    let (cert, key) = backend_client_identity_pem_pair();
    let (_, other_key) = backend_client_identity_pem_pair();
    let secret = |data: Option<Vec<(&str, Vec<u8>)>>| Secret {
        data: data.map(|entries| {
            entries
                .into_iter()
                .map(|(name, value)| (name.to_string(), ByteString(value)))
                .collect()
        }),
        ..Default::default()
    };
    let malformed = |reasons: &[&str]| {
        Some(TlsKeypairSecretProblem::Malformed(
            reasons.iter().map(|reason| reason.to_string()).collect(),
        ))
    };
    let missing = "missing required keys 'tls.crt' and/or 'tls.key'";

    assert_eq!(check_tls_keypair_secret(&secret(None)), malformed(&["no data"]));
    assert_eq!(
        check_tls_keypair_secret(&secret(Some(vec![("tls.crt", cert.clone())]))),
        malformed(&[missing])
    );
    assert_eq!(
        check_tls_keypair_secret(&secret(Some(vec![("tls.key", key.clone())]))),
        malformed(&[missing])
    );
    assert_eq!(
        check_tls_keypair_secret(&secret(Some(vec![("tls.crt", Vec::new()), ("tls.key", key.clone())]))),
        malformed(&["empty certificate or key data"])
    );
    assert_eq!(
        check_tls_keypair_secret(&secret(Some(vec![
            ("tls.crt", b"bad".to_vec()),
            ("tls.key", key.clone())
        ]))),
        malformed(&["invalid certificate PEM data"])
    );
    assert_eq!(
        check_tls_keypair_secret(&secret(Some(vec![
            ("tls.crt", cert.clone()),
            ("tls.key", b"bad".to_vec())
        ]))),
        malformed(&["invalid private key PEM data"])
    );
    assert_eq!(
        check_tls_keypair_secret(&secret(Some(vec![
            ("tls.crt", b"bad".to_vec()),
            ("tls.key", b"bad".to_vec())
        ]))),
        malformed(&["invalid certificate PEM data", "invalid private key PEM data"]),
        "certificate problems are reported before key problems"
    );
    assert!(matches!(
        check_tls_keypair_secret(&secret(Some(vec![("tls.crt", cert.clone()), ("tls.key", other_key)]))),
        Some(TlsKeypairSecretProblem::KeyMismatch(_))
    ));
    assert_eq!(
        check_tls_keypair_secret(&secret(Some(vec![("tls.crt", cert), ("tls.key", key)]))),
        None
    );
}

#[test]
fn listener_serving_secret_reports_every_malformed_reason_in_order() {
    let runtime = ControllerRuntime::default();
    let gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge", "namespace": "gw-ns"},
        "spec": {"gatewayClassName": "test", "listeners": [
            {"name": "https", "protocol": "HTTPS", "port": 443, "tls": {"certificateRefs": [{"name": "bad"}]}}
        ]}
    }))
    .unwrap();
    let mut listener = gateway.spec.listeners.as_ref().unwrap()[0].clone();
    listener.tls.as_mut().unwrap().resolved_certificate_refs = Some(vec![ResolvedServingCertificateReference {
        index: 0,
        source: ServingCertificateSourceIdentity {
            group: String::new(),
            kind: "Secret".to_string(),
            namespace: "gw-ns".to_string(),
            name: "bad".to_string(),
        },
        secret: Some(Secret {
            data: Some(BTreeMap::from([
                ("tls.crt".to_string(), ByteString(b"bad".to_vec())),
                ("tls.key".to_string(), ByteString(b"bad".to_vec())),
            ])),
            ..Default::default()
        }),
        error: None,
    }]);

    let messages: Vec<String> = validate_listener_resolved_refs(&gateway, &listener, &runtime)
        .iter()
        .map(|error| error.message())
        .collect();
    assert_eq!(
        messages,
        [
            "Secret 'gw-ns/bad' invalid: invalid certificate PEM data",
            "Secret 'gw-ns/bad' invalid: invalid private key PEM data",
        ]
    );
}
