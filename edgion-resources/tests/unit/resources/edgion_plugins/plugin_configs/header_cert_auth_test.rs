use super::*;

#[test]
fn test_default_config() {
    let cfg = HeaderCertAuthConfig::default();
    assert_eq!(cfg.mode, CertSourceMode::Header);
    assert_eq!(cfg.certificate_header_name, "X-Client-Cert");
    assert_eq!(cfg.error_status, 401);
    assert_eq!(cfg.forward_policy, CertForwardPolicy::Sanitize);
    assert!(!cfg.require_backend_mtls);
}

#[test]
fn backend_mtls_is_opt_in_and_survives_sync() {
    let mut input = serde_json::json!({"mode":"Connection"});
    let parse = |v| serde_json::from_value::<HeaderCertAuthConfig>(v);
    assert!(!parse(input.clone()).unwrap().require_backend_mtls);
    input["requireBackendMtls"] = true.into();
    let cfg = parse(input.clone()).unwrap();
    assert!(cfg.detect_validation_error().is_none());
    let wire = serde_json::to_value(cfg).unwrap();
    assert_eq!(wire["requireBackendMtls"], true);
    assert!(parse(wire).unwrap().require_backend_mtls);
    input["requireBackendMtls"] = "true".into();
    assert!(parse(input).is_err());
}

#[test]
fn test_detect_validation_error_requires_ca_for_header_mode() {
    let cfg = HeaderCertAuthConfig::default();
    let err = cfg.detect_validation_error();
    assert!(err.is_some());
    assert!(err.unwrap().contains("caSecretRefs"));
}

#[test]
fn test_detect_validation_error_connection_mode_without_ca_ok() {
    let cfg = HeaderCertAuthConfig {
        mode: CertSourceMode::Connection,
        ..Default::default()
    };
    assert!(cfg.detect_validation_error().is_none());
}

#[test]
fn configured_header_names_require_http_tokens_without_normalization() {
    for mode in ["Header", "Connection"] {
        for field in [
            "certificateHeaderName",
            "consumerHeader",
            "dnHeader",
            "sanHeader",
            "fingerprintHeader",
        ] {
            for name in [
                "private name",
                "private\tname",
                "private:name",
                "private-é",
                "X-Mixed!#$%&'*+-.^_`|~09",
            ] {
                let mut value = serde_json::json!({"mode": mode, "caSecretRefs": [{"name": "ca"}]});
                if mode == "Header" {
                    value["trustedIpRefs"] = serde_json::json!([{"name":"proxies"}]);
                }
                let path = if field == "certificateHeaderName" {
                    value[field] = name.into();
                    field.to_string()
                } else {
                    value["upstreamHeaders"] = serde_json::json!({field: name});
                    format!("upstreamHeaders.{field}")
                };
                let config: HeaderCertAuthConfig = serde_json::from_value(value).unwrap();
                let before = serde_json::to_value(&config).unwrap();
                if name.starts_with("X-Mixed") {
                    assert_eq!(config.detect_validation_error(), None);
                } else {
                    assert_eq!(
                        config.detect_validation_error(),
                        Some(format!("{path} must be a valid HTTP header name"))
                    );
                }
                assert_eq!(serde_json::to_value(&config).unwrap(), before);
            }
        }
    }
}

#[test]
fn header_cert_auth_requires_explicit_trust_and_one_forwarding_policy() {
    use serde_json::json;
    let header = json!({"caSecretRefs":[{"name":"ca"}], "trustedIpRefs":[{"name":"proxies"}]});
    for (mode, policy, valid) in [
        ("Header", "Sanitize", true),
        ("Header", "ForwardOnly", true),
        ("Header", "SanitizeSet", false),
        ("Connection", "Sanitize", true),
        ("Connection", "ForwardOnly", false),
        ("Connection", "SanitizeSet", true),
    ] {
        let mut wire = if mode == "Header" {
            header.clone()
        } else {
            json!({"mode":mode})
        };
        wire["forwardPolicy"] = json!(policy);
        let config: HeaderCertAuthConfig = serde_json::from_value(wire).unwrap();
        assert_eq!(config.detect_validation_error().is_none(), valid);
        let encoded = serde_json::to_value(&config).unwrap();
        assert_eq!(encoded["forwardPolicy"], policy);
        assert!(encoded.get("hideCredentials").is_none());
        if mode == "Header" {
            assert_eq!(encoded["trustedIpRefs"], header["trustedIpRefs"]);
        }
    }
    for wire in [
        json!({"caSecretRefs":[{"name":"ca"}]}),
        json!({"caSecretRefs":[{"name":"ca"}],"trustedIpRefs":[]}),
        json!({"caSecretRefs":[{"name":"ca"}],"trustedIpRefs":[{"name":" "}]}),
        json!({"mode":"Connection","trustedIpRefs":[{"name":"proxy"}]}),
    ] {
        let config: HeaderCertAuthConfig = serde_json::from_value(wire).unwrap();
        assert!(config.detect_validation_error().unwrap().contains("trustedIpRefs"));
    }
    for field in ["trustedIps", "ipRefs", "hideCredentials", "forwardPolcy"] {
        let mut wire = header.clone();
        wire[field] = json!(false);
        let config: HeaderCertAuthConfig = serde_json::from_value(wire).unwrap();
        assert!(config.detect_validation_error().is_some());
        let encoded = serde_json::to_value(&config).unwrap();
        assert!(encoded.get(field).is_none());
        let restored: HeaderCertAuthConfig = serde_json::from_value(encoded).unwrap();
        assert!(restored.detect_validation_error().is_some());
    }
}

#[test]
fn certificate_header_cannot_own_transport_or_active_identity_names() {
    let mut config = HeaderCertAuthConfig {
        mode: CertSourceMode::Connection,
        forward_policy: CertForwardPolicy::SanitizeSet,
        ..Default::default()
    };
    for name in [
        "HOST",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Proxy-Authorization",
        "x-anonymous-consumer",
        "X-CONSUMER-USERNAME",
        "X-client-cert-fingerprint",
    ] {
        config.certificate_header_name = name.into();
        assert!(config.detect_validation_error().is_some(), "{name}");
    }
    config.certificate_header_name = "x-client-cert-san".into();
    assert!(config.detect_validation_error().is_none());
    config.skip_consumer_lookup = true;
    assert!(config.detect_validation_error().is_some());
    config.allow_anonymous = true;
    config.certificate_header_name = "x-consumer-username".into();
    assert!(config.detect_validation_error().is_some());
}

#[test]
fn gateway_owned_headers_cannot_carry_certificates_or_identity() {
    for name in [
        "X-Forwarded-FOR",
        "X-Edgion-Region-Hop",
        "x-MIRROR",
        "TraceParent",
        "TraceState",
        "X-TRACE-id",
        "Grpc-Timeout",
    ] {
        let mut config = HeaderCertAuthConfig {
            mode: CertSourceMode::Connection,
            certificate_header_name: name.into(),
            ..Default::default()
        };
        assert!(config
            .detect_validation_error()
            .unwrap()
            .contains("certificateHeaderName"));
        config.certificate_header_name = default_cert_header_name();
        for field in ["consumerHeader", "dnHeader", "sanHeader", "fingerprintHeader"] {
            let mut wire = serde_json::to_value(&config).unwrap();
            wire["upstreamHeaders"][field] = name.into();
            let config: HeaderCertAuthConfig = serde_json::from_value(wire).unwrap();
            assert!(config.detect_validation_error().unwrap().contains(field));
        }
    }
}

#[test]
fn header_cert_auth_schema_exposes_only_authored_trust_settings() {
    let schema = serde_json::to_value(schemars::schema_for!(HeaderCertAuthConfig)).unwrap();
    let properties = schema["properties"].as_object().unwrap();
    for name in ["trustedIpRefs", "forwardPolicy"] {
        assert!(properties.contains_key(name), "{name}");
    }
    for name in [
        "trusted",
        "resolvedRefs",
        "invalidInput",
        "resolvedCaSecrets",
        "hideCredentials",
    ] {
        assert!(!properties.contains_key(name), "{name}");
    }
}

#[test]
fn header_name_empty_and_control_checks_keep_cross_field_precedence() {
    let mut config = HeaderCertAuthConfig {
        certificate_header_name: "private name".into(),
        ..Default::default()
    };
    config.upstream_headers.consumer_header = " ".into();
    assert_eq!(
        config.detect_validation_error().as_deref(),
        Some("upstreamHeaders entries cannot be empty")
    );
    config.upstream_headers.consumer_header = "private:name".into();
    for control in ["private\rname", "private\nname", "private\0name"] {
        config.upstream_headers.fingerprint_header = control.into();
        assert_eq!(
            config.detect_validation_error().as_deref(),
            Some("upstreamHeaders entries contain invalid control characters")
        );
        config.certificate_header_name = control.into();
        assert_eq!(
            config.detect_validation_error().as_deref(),
            Some("certificateHeaderName contains invalid control characters")
        );
        config.certificate_header_name = "private name".into();
    }
    config.certificate_header_name = String::new();
    assert_eq!(
        config.detect_validation_error().as_deref(),
        Some("certificateHeaderName cannot be empty")
    );
}
