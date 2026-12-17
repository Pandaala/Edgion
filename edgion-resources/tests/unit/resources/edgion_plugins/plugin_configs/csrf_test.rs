use super::*;

#[test]
fn csrf_deserializes_secret_ref() {
    let json = r#"{"secretRef":{"name":"csrf-key"}}"#;
    let c: CsrfConfig = serde_json::from_str(json).unwrap();
    assert_eq!(c.secret_ref.as_ref().unwrap().name, "csrf-key");
    assert!(c.resolved_key.is_none());
    assert_eq!(c.expires, 7200);
    assert_eq!(c.name, "apisix-csrf-token");
    assert!(c.origin_policy.is_none());
    assert!(serde_json::to_value(&c).unwrap().get("originPolicy").is_none());
}

#[test]
fn origin_policy_defaults_and_round_trip_through_sync() {
    let mut config: CsrfConfig = serde_json::from_str(r#"{"secretRef":{"name":"key"},"originPolicy":{}}"#).unwrap();
    let policy = config.origin_policy.as_ref().unwrap();
    assert!(!policy.require_origin);
    assert!(policy.additional_origins.is_empty());
    assert!(config.validation_error().is_none());
    for invalid in [
        r#"{"allowedOrigins":[]}"#,
        r#"{"allowMissingOrigin":true}"#,
        r#"{"requireOrigins":true}"#,
    ] {
        assert!(serde_json::from_str::<CsrfOriginPolicy>(invalid).is_err());
    }
    config.origin_policy = Some(CsrfOriginPolicy {
        additional_origins: vec!["https://app.example.com".into()],
        require_origin: true,
    });
    let wire = serde_json::to_value(&config).unwrap();
    assert_eq!(
        wire["originPolicy"],
        serde_json::json!({
            "additionalOrigins": ["https://app.example.com"], "requireOrigin": true
        })
    );
    let synced: CsrfConfig = serde_json::from_value(wire).unwrap();
    let policy = synced.origin_policy.unwrap();
    assert_eq!(policy.additional_origins, ["https://app.example.com"]);
    assert!(policy.require_origin);
    for name in ["ORIGIN", "Referer", "Sec-Fetch-Site"] {
        config.name = name.into();
        assert!(config.validation_error().is_some());
    }
}

#[test]
fn origin_compares_scheme_host_and_effective_port() {
    let origin = CsrfOrigin::parse("HTTPS://APP.Example.com").unwrap();
    assert_eq!(
        Some(&origin),
        CsrfOrigin::target("https", "app.example.com:443", 443).as_ref()
    );
    assert_ne!(origin, CsrfOrigin::parse("http://app.example.com:443").unwrap());
    assert_ne!(origin, CsrfOrigin::parse("https://app.example.com:8443").unwrap());
    assert!(CsrfOrigin::target("https", "app.example.com:443", 8443).is_none());
    assert!(CsrfOrigin::target("http", "app.example.com", 0).is_none());
    assert_eq!(
        CsrfOrigin::parse("http://[2001:db8::1]").unwrap(),
        CsrfOrigin::target("http", "[2001:db8:0::1]:80", 80).unwrap()
    );
    assert_eq!(
        CsrfOrigin::parse("http://127.0.0.1").unwrap(),
        CsrfOrigin::parse("http://127.0.0.1:80").unwrap()
    );
}

#[test]
fn invalid_origin_configuration_fails_without_echoing_the_input() {
    for value in [
        "*",
        "null",
        "example.com",
        "https://*.example.com",
        "https://",
        "ftp://example.com",
        "https://user@example.com",
        "https://example.com/",
        "https://example.com/path",
        "https://example.com?query",
        "https://example.com#fragment",
        "https://example.com:0",
        "https://example.com:65536",
        "https://example.com:",
        "https://example.com,https://other.com",
    ] {
        let config = CsrfConfig {
            resolved_key: Some("k".into()),
            origin_policy: Some(CsrfOriginPolicy {
                additional_origins: vec![value.to_string()],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            config.validation_error().as_deref(),
            Some("CSRF config: originPolicy.additionalOrigins[0] must be an exact HTTP(S) origin"),
            "{value}"
        );
    }
}

#[test]
fn csrf_rejects_inline_key() {
    let json = r#"{"key":"leaked"}"#;
    assert!(serde_json::from_str::<CsrfConfig>(json).is_err());
}

#[test]
fn csrf_validation_requires_secret_ref_or_resolved() {
    use crate::resources::edgion_plugins::PluginValidation;
    let empty = CsrfConfig::default();
    assert!(empty.validation_error().is_some());
    let with_ref = CsrfConfig {
        secret_ref: Some(crate::resources::gateway::SecretObjectReference {
            group: None,
            kind: None,
            name: "k".into(),
            namespace: None,
        }),
        ..Default::default()
    };
    assert!(with_ref.validation_error().is_none());
    let with_resolved = CsrfConfig {
        resolved_key: Some("k".into()),
        ..Default::default()
    };
    assert!(with_resolved.validation_error().is_none());
}

#[test]
fn csrf_resolved_key_redacted_under_guard() {
    let cfg = CsrfConfig {
        resolved_key: Some("SUPER-SECRET".to_string()),
        ..Default::default()
    };
    let redacted = {
        let _g = crate::redact::AdminRedactGuard::new();
        serde_json::to_value(&cfg).unwrap()
    };
    assert_eq!(redacted["resolvedKey"], "[redacted]");
    let plain = serde_json::to_value(&cfg).unwrap();
    assert_eq!(plain["resolvedKey"], "SUPER-SECRET");
}

#[test]
fn csrf_validation_requires_a_positive_expiration() {
    for expires in [0, -1, i64::MIN] {
        let cfg = CsrfConfig {
            resolved_key: Some("k".into()),
            expires,
            ..Default::default()
        };
        assert_eq!(
            cfg.validation_error().as_deref(),
            Some("CSRF config: 'expires' must be positive")
        );
    }

    let cfg = CsrfConfig {
        resolved_key: Some("k".into()),
        expires: 1,
        ..Default::default()
    };
    assert!(cfg.validation_error().is_none());
}

#[test]
fn csrf_validation_bounds_the_shared_header_and_cookie_token_name() {
    for name in [
        default_name(),
        "x".repeat(HEADER_NAME_MAX_LEN as usize),
        "x-cookie".to_string(),
    ] {
        let cfg = CsrfConfig {
            resolved_key: Some("k".into()),
            name,
            ..Default::default()
        };
        assert!(cfg.validation_error().is_none());
    }

    for name in [
        String::new(),
        "bad name".to_string(),
        "bad:name".to_string(),
        "x".repeat(HEADER_NAME_MAX_LEN as usize + 1),
    ] {
        let cfg = CsrfConfig {
            resolved_key: Some("k".into()),
            name,
            ..Default::default()
        };
        assert_eq!(
            cfg.validation_error().as_deref(),
            Some("CSRF config: 'name' must be a valid HTTP token of at most 256 bytes")
        );
    }
}

#[test]
fn csrf_validation_rejects_the_cookie_header_name_case_insensitively() {
    for name in ["cookie", "Cookie", "COOKIE"] {
        let cfg = CsrfConfig {
            resolved_key: Some("k".into()),
            name: name.to_string(),
            ..Default::default()
        };
        assert_eq!(
            cfg.validation_error().as_deref(),
            Some("CSRF config: 'name' must not be 'cookie'")
        );
    }
}
