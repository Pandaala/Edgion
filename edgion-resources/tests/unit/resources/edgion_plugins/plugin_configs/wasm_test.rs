use super::*;

fn plugin_config() -> WasmConfig {
    serde_json::from_value(serde_json::json!({"artifactRefs":[{"name":"demo"}]})).unwrap()
}

fn empty_artifact() -> WasmArtifact {
    WasmArtifact {
        source: Default::default(),
        sha256: None,
    }
}

fn file_artifact() -> WasmArtifact {
    let mut artifact = empty_artifact();
    artifact.source.file = Some("modules/demo.wasm".into());
    artifact
}

#[test]
fn file_paths_cannot_escape_the_wasm_directory() {
    let mut artifact = empty_artifact();
    for name in ["", "../a", "a/../b", "/a", "./a", "a//b", "a/", "C:\\a", "a\0b"] {
        artifact.source.file = Some(name.into());
        assert!(artifact.validate_descriptor().is_err());
    }
}

#[test]
fn validation_error_returns_field_error_without_validate_call() {
    // No references set at all → invalid.
    let config = WasmConfig::default();
    assert!(config.validation_error().is_some());
}

#[test]
fn valid_file_source_passes() {
    assert!(file_artifact().validate_descriptor().is_ok());
}

#[test]
fn two_sources_rejected() {
    let mut c = file_artifact();
    c.source.inline = Some("AA==".to_string());
    assert!(c.validate_descriptor().unwrap_err().contains("exactly one"));
}

#[test]
fn url_requires_sha256() {
    let mut c = empty_artifact();
    c.source.url = Some("https://example.com/m.wasm".to_string());
    assert!(c.validate_descriptor().unwrap_err().contains("sha256"));
    c.sha256 = Some("a".repeat(64));
    assert!(c.validate_descriptor().is_ok());
}

#[test]
fn url_metrics_label_is_redacted_bounded_and_generation_stable() {
    let source = |url: &str| WasmSourceSpec {
        url: Some(url.to_string()),
        ..Default::default()
    };
    let first = source("https://alice:password@artifacts.example/tenant/private/module.wasm?token=first#secret")
        .metrics_label();
    let rotated =
        source("https://bob:other@artifacts.example/tenant/private/module.wasm?token=second#other").metrics_label();

    assert_eq!(first, rotated);
    assert!(first.starts_with("url:https://artifacts.example#"), "got: {first}");
    for secret in [
        "alice",
        "password",
        "tenant",
        "private",
        "module.wasm",
        "token",
        "secret",
    ] {
        assert!(!first.contains(secret), "label leaked {secret}: {first}");
    }
    assert!(first.len() <= MAX_SOURCE_METRICS_LABEL_BYTES);

    let other_path = source("https://artifacts.example/other/module.wasm").metrics_label();
    assert_ne!(first, other_path, "different URL paths need distinct source identities");

    let long_host = format!("https://{}.example/module.wasm", "a".repeat(180));
    let long_label = source(&long_host).metrics_label();
    assert!(long_label.len() <= MAX_SOURCE_METRICS_LABEL_BYTES, "got: {long_label}");
}

#[test]
fn invalid_url_validation_does_not_echo_the_configured_value() {
    let mut c = empty_artifact();
    let configured = "file://user:password@host/private/module.wasm?token=secret";
    c.source.url = Some(configured.to_string());
    c.sha256 = Some("a".repeat(64));
    let error = c.validate_descriptor().unwrap_err();
    assert!(!error.contains(configured), "got: {error}");
    assert!(!error.contains("password"), "got: {error}");
}

#[test]
fn bad_sha256_rejected() {
    let mut c = file_artifact();
    c.sha256 = Some("xyz".to_string());
    assert!(c.validate_descriptor().is_err());
}

#[test]
fn bad_inline_base64_rejected() {
    let mut c = empty_artifact();
    c.source.inline = Some("!!not-base64!!".to_string());
    assert!(c.validate_descriptor().unwrap_err().contains("base64"));
}

#[test]
fn fetch_requires_url_source() {
    let mut c = file_artifact();
    c.source.fetch = Some(WasmFetchSpec::default());
    assert!(c.validate_descriptor().unwrap_err().contains("source.url"));

    let mut c = empty_artifact();
    c.source.url = Some("https://artifacts.internal/m.wasm".to_string());
    c.sha256 = Some("a".repeat(64));
    c.source.fetch = Some(WasmFetchSpec {
        timeout_ms: default_fetch_timeout_ms(),
        ..Default::default()
    });
    assert!(c.validate_descriptor().is_ok());
}

#[test]
fn fetch_bounds_validated() {
    let mut c = empty_artifact();
    c.source.url = Some("https://artifacts.internal/m.wasm".to_string());
    c.sha256 = Some("a".repeat(64));
    let mut fetch = WasmFetchSpec {
        timeout_ms: 0,
        ..Default::default()
    };
    c.source.fetch = Some(fetch.clone());
    assert!(c.validate_descriptor().unwrap_err().contains("timeoutMs"));

    fetch.timeout_ms = 5000;
    fetch.retry = Some(WasmFetchRetry {
        attempts: 0,
        backoff_ms: 100,
    });
    c.source.fetch = Some(fetch.clone());
    assert!(c.validate_descriptor().unwrap_err().contains("attempts"));

    fetch.retry = Some(WasmFetchRetry {
        attempts: 3,
        backoff_ms: 60_000,
    });
    c.source.fetch = Some(fetch);
    assert!(c.validate_descriptor().unwrap_err().contains("backoffMs"));
}

#[test]
fn fetch_serde_camel_case_and_resolved_field_not_deserializable_from_crd_path() {
    let json = r#"{
            "source": {
                "url": "https://artifacts.internal/m.wasm",
                "fetch": {
                    "authHeaderSecretRef": {"name": "repo-token", "key": "authorization"},
                    "timeoutMs": 3000,
                    "retry": {"attempts": 2, "backoffMs": 250}
                }
            },
            "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        }"#;
    let c: WasmArtifact = serde_json::from_str(json).unwrap();
    let fetch = c.source.fetch.as_ref().unwrap();
    assert_eq!(fetch.timeout_ms, 3000);
    assert_eq!(fetch.retry.as_ref().unwrap().attempts, 2);
    let auth = fetch.auth_header_secret_ref.as_ref().unwrap();
    assert_eq!(auth.secret.name, "repo-token");
    assert_eq!(auth.key, "authorization");
    assert!(c.validate_descriptor().is_ok());
}

#[test]
fn callout_origin_normalization() {
    for (raw, expected) in [
        ("https://auth.example.com", Some("https://auth.example.com:443")),
        ("http://svc:8080/", Some("http://svc:8080")),
        ("https://a.example.com/v1", None),
        ("ftp://a.example.com", None),
        ("https://user:pw@a.example.com", None),
        ("https://a.example.com?q=1", None),
    ] {
        assert_eq!(
            normalize_callout_origin(raw).ok().as_deref(),
            expected,
            "diagnostic normalization result for {raw}"
        );
        assert_eq!(
            normalize_callout_origin_quiet(raw).as_deref(),
            expected,
            "quiet runtime normalization result for {raw}"
        );
    }
}

#[test]
fn callout_config_validated() {
    let mut c = plugin_config();
    c.callout_allowlist = vec!["https://auth.example.com".to_string()];
    assert!(c.validate().is_ok());
    c.callout_allowlist = vec!["https://a.example.com/deny-path".to_string()];
    assert!(c.validate().unwrap_err().contains("calloutAllowlist"));
    c.callout_allowlist = vec![];
    c.callout_timeout_ms = 0;
    assert!(c.validate().unwrap_err().contains("calloutTimeoutMs"));
}

#[test]
fn resolved_auth_header_redacted_under_admin_guard() {
    let fetch = WasmFetchSpec {
        resolved_auth_header: Some("Bearer real-token".to_string()),
        timeout_ms: default_fetch_timeout_ms(),
        ..Default::default()
    };
    // conf_sync path (no guard): real value ships to the gateway.
    let plain = serde_json::to_value(&fetch).unwrap();
    assert_eq!(plain["resolvedAuthHeader"], "Bearer real-token");
    // Admin path (guard active): value collapses to "[redacted]".
    let _guard = crate::redact::AdminRedactGuard::new();
    let redacted = serde_json::to_value(&fetch).unwrap();
    assert_eq!(redacted["resolvedAuthHeader"], "[redacted]");
}

#[test]
fn oversized_inline_rejected_with_guidance() {
    use base64::Engine as _;
    let mut c = empty_artifact();
    let bytes = vec![0u8; MAX_INLINE_DECODED_BYTES + 1];
    c.source.inline = Some(base64::engine::general_purpose::STANDARD.encode(&bytes));
    let err = c.validate_descriptor().unwrap_err();
    assert!(err.contains("inline cap"), "got: {err}");
    assert!(err.contains("file or url"), "got: {err}");
    // At the cap exactly it still passes.
    let bytes = vec![0u8; MAX_INLINE_DECODED_BYTES];
    c.source.inline = Some(base64::engine::general_purpose::STANDARD.encode(&bytes));
    assert!(c.validate_descriptor().is_ok());
}

#[test]
fn timeout_and_pool_bounds() {
    let mut c = plugin_config();
    c.timeout_ms = 0;
    assert!(c.validate().is_err());
    c.timeout_ms = 10_001;
    assert!(c.validate().is_err());
    c.timeout_ms = 100;
    c.instance_pool_size = 0;
    assert!(c.validate().is_err());
    c.instance_pool_size = 65;
    assert!(c.validate().is_err());
}

#[test]
fn serde_camel_case_roundtrip() {
    let json = r#"{
            "artifactRefs": [{"name":"demo"}],
            "pluginConfig": { "json": {} },
            "vmConfig": { "base64": "/wA=" },
            "failOpen": true,
            "timeoutMs": 50,
            "instancePoolSize": 4
        }"#;
    let c: WasmConfig = serde_json::from_str(json).unwrap();
    assert_eq!(c.artifact_refs[0].name, "demo");
    assert!(c.fail_open);
    assert_eq!(c.timeout_ms, 50);
    assert_eq!(c.instance_pool_size, 4);
    assert_eq!(c.plugin_config.as_ref().unwrap().guest_bytes().unwrap(), b"{}");
    assert_eq!(c.vm_config.as_ref().unwrap().guest_bytes().unwrap(), [0xff, 0x00]);
    let roundtrip: WasmConfig = serde_json::from_value(serde_json::to_value(&c).unwrap()).unwrap();
    assert_eq!(
        roundtrip.plugin_config.unwrap().guest_bytes().unwrap(),
        b"{}",
        "conf_sync serde roundtrip must preserve the representation and effective bytes"
    );
}

#[test]
fn raw_config_accepts_all_three_strict_shapes() {
    let string: WasmRawConfig = serde_json::from_str(r#"{"string":"hello"}"#).unwrap();
    let json: WasmRawConfig = serde_json::from_str(r#"{"json":{"b":2,"a":1}}"#).unwrap();
    let base64: WasmRawConfig = serde_json::from_str(r#"{"base64":"aGVsbG8="}"#).unwrap();
    assert_eq!(string.guest_bytes().unwrap(), b"hello");
    assert_eq!(json.guest_bytes().unwrap(), br#"{"a":1,"b":2}"#);
    assert_eq!(base64.guest_bytes().unwrap(), b"hello");
}

#[test]
fn raw_config_rejects_bare_missing_multiple_and_unknown_shapes() {
    for invalid in [
        r#""legacy""#,
        r#"{}"#,
        r#"{"string":"a","base64":"YQ=="}"#,
        r#"{"string":"a","typo":true}"#,
        r#"{"typo":"a"}"#,
    ] {
        assert!(
            serde_json::from_str::<WasmRawConfig>(invalid).is_err(),
            "shape must be rejected: {invalid}"
        );
    }
}

#[test]
fn raw_config_json_schema_is_a_strict_three_way_union() {
    let schema = serde_json::to_value(schemars::schema_for!(WasmRawConfig)).unwrap();
    let any_of = schema["anyOf"].as_array().expect("untagged union must use anyOf");
    assert_eq!(any_of.len(), 3);
    let rendered = serde_json::to_string(&schema).unwrap();
    for selector in ["string", "json", "base64"] {
        assert!(rendered.contains(&format!("\"{selector}\"")));
    }
    assert_eq!(
        rendered.matches("\"additionalProperties\":false").count(),
        3,
        "every selector object must reject unknown or second fields"
    );
}

#[test]
fn raw_base64_is_strict_canonical_standard() {
    for invalid in ["***", "YQ", "YQ=", "YR==", "YQ==\n"] {
        let config = WasmRawConfig::base64(invalid);
        assert!(config.guest_bytes().is_err(), "base64 must be rejected: {invalid:?}");
    }
    assert_eq!(WasmRawConfig::base64("YQ==").guest_bytes().unwrap(), b"a");
}

#[test]
fn raw_config_decoded_cap_boundary() {
    use base64::Engine as _;

    let at_cap = vec![0xff; MAX_WASM_RAW_CONFIG_BYTES];
    let encoded = base64::engine::general_purpose::STANDARD.encode(&at_cap);
    assert_eq!(encoded.len(), MAX_WASM_RAW_BASE64_BYTES);
    assert_eq!(WasmRawConfig::base64(encoded).guest_bytes().unwrap(), at_cap);

    let over_cap = vec![0xff; MAX_WASM_RAW_CONFIG_BYTES + 1];
    let encoded = base64::engine::general_purpose::STANDARD.encode(over_cap);
    let error = WasmRawConfig::base64(encoded).guest_bytes().unwrap_err();
    assert!(error.contains("64KiB"), "got: {error}");

    assert!(WasmRawConfig::string("x".repeat(MAX_WASM_RAW_CONFIG_BYTES))
        .guest_bytes()
        .is_ok());
    assert!(WasmRawConfig::string("x".repeat(MAX_WASM_RAW_CONFIG_BYTES + 1))
        .guest_bytes()
        .is_err());
}

#[test]
fn raw_json_is_recursive_compact_and_accepts_every_value_kind() {
    let config: WasmRawConfig =
        serde_json::from_str(r#"{"json":{"z":{"b":1,"a":2},"a":[null,true,"x"],"n":1.0}}"#).unwrap();
    assert_eq!(
        config.guest_bytes().unwrap(),
        br#"{"a":[null,true,"x"],"n":1.0,"z":{"a":2,"b":1}}"#
    );

    for (input, expected) in [
        (r#"{"json":null}"#, "null"),
        (r#"{"json":true}"#, "true"),
        (r#"{"json":7}"#, "7"),
        (r#"{"json":"text"}"#, r#""text""#),
        (r#"{"json":[3,2,1]}"#, "[3,2,1]"),
    ] {
        let value: WasmRawConfig = serde_json::from_str(input).unwrap();
        assert_eq!(value.guest_bytes().unwrap(), expected.as_bytes());
    }
}

#[test]
fn raw_json_canonical_bytes_obey_cap() {
    let at_cap_payload = "x".repeat(MAX_WASM_RAW_CONFIG_BYTES - 2);
    let at_cap = WasmRawConfig::Json(WasmRawJson {
        json: Value::String(at_cap_payload),
    });
    assert_eq!(at_cap.guest_bytes().unwrap().len(), MAX_WASM_RAW_CONFIG_BYTES);

    let over_cap = WasmRawConfig::Json(WasmRawJson {
        json: Value::String("x".repeat(MAX_WASM_RAW_CONFIG_BYTES - 1)),
    });
    assert!(over_cap.guest_bytes().is_err());
}

#[test]
fn wasm_validation_names_raw_config_field_without_echoing_content() {
    let marker = "sensitive-marker";
    let mut config = plugin_config();
    config.plugin_config = Some(WasmRawConfig::string(format!(
        "{marker}{}",
        "x".repeat(MAX_WASM_RAW_CONFIG_BYTES)
    )));
    let error = config.validate().unwrap_err();
    assert!(error.starts_with("pluginConfig decoded value exceeds"));
    assert!(!error.contains(marker));
}

#[test]
fn oci_source_counts_in_exactly_one() {
    // oci alone is a valid single source (sha256 not required).
    let mut c = empty_artifact();
    c.source.oci = Some(super::super::wasm_oci::WasmOciSpec {
        image: "registry.internal/wasm/demo:1.0".to_string(),
        ..Default::default()
    });
    assert!(c.validate_descriptor().is_ok());
    // oci + file violates exactly-one.
    c.source.file = Some("./demo.wasm".to_string());
    let err = c.validate_descriptor().unwrap_err();
    assert!(err.contains("exactly one"), "got: {err}");
}

#[test]
fn oci_image_syntax_validated() {
    let mut c = empty_artifact();
    c.source.oci = Some(super::super::wasm_oci::WasmOciSpec {
        image: "no-registry-host:1.0".to_string(),
        ..Default::default()
    });
    let err = c.validate_descriptor().unwrap_err();
    assert!(err.contains("source.oci.image"), "got: {err}");
}

#[test]
fn file_and_oci_metrics_labels_bound_the_complete_utf8_label() {
    let file = |path: String| {
        WasmSourceSpec {
            file: Some(path),
            ..Default::default()
        }
        .metrics_label()
    };
    let exact = "x".repeat(MAX_SOURCE_METRICS_LABEL_BYTES - "file:".len());
    assert_eq!(file(exact.clone()), format!("file:{exact}"));
    let long = "€".repeat(40);
    let first = file(format!("{long}/a.wasm"));
    assert!(first.starts_with("file:#"));
    assert_eq!(first.len(), "file:#".len() + 16);
    assert_eq!(first, file(format!("{long}/a.wasm")));
    assert_ne!(first, file(format!("{long}/b.wasm")));

    let image = |tag: &str| {
        WasmSourceSpec {
            oci: Some(WasmOciSpec {
                image: format!("registry.example.com/{}:{tag}", "m".repeat(90)),
                ..Default::default()
            }),
            ..Default::default()
        }
        .metrics_label()
    };
    let label = image("v1");
    assert!(label.starts_with("oci:#"));
    assert_eq!(label.len(), "oci:#".len() + 16);
    assert_eq!(label, image("v1"));
    assert_ne!(label, image("v2"));
}

#[test]
fn oci_metrics_label() {
    let mk = |image: &str| WasmSourceSpec {
        oci: Some(super::super::wasm_oci::WasmOciSpec {
            image: image.to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let a = mk("r.io/mod:1.0");
    let b = mk("r.io/mod:2.0");
    assert_ne!(a.metrics_label(), b.metrics_label());
    assert_eq!(a.metrics_label(), "oci:r.io/mod:1.0");
    let digest = format!("sha256:{}", "c".repeat(64));
    let pinned = mk(&format!("r.io/mod@{digest}"));
    assert_eq!(pinned.metrics_label(), format!("oci:r.io/mod@{}", &"c".repeat(64)[..8]));
    // resolved_pull_secret must not affect the metrics label.
    let mut c = mk("r.io/mod:1.0");
    c.oci.as_mut().unwrap().resolved_pull_secret = Some("x".to_string());
    assert_eq!(c.metrics_label(), a.metrics_label());
}

#[test]
fn rejected_callout_origins_never_enter_validation_diagnostics() {
    use crate::resources::edgion_plugins::EdgionPlugins;

    for (raw, expected) in [
        ("private-invalid-url", "origin is not a valid URL"),
        (
            "https://private-user:private-password@auth.example:private-port",
            "origin is not a valid URL",
        ),
        (
            "ftp://private-user:private-password@auth.example/private-path?token=private-token",
            "only http/https origins are allowed",
        ),
        (
            "https://private-user:private-password@auth.example",
            "credentials are not allowed in an origin",
        ),
        (
            "https://auth.example/private-path",
            "origin only: no path, query, or fragment",
        ),
        (
            "https://auth.example?token=private-token",
            "origin only: no path, query, or fragment",
        ),
        (
            "https://auth.example#private-fragment",
            "origin only: no path, query, or fragment",
        ),
        (
            "https://private-user:private-password@auth.example?token=private-token",
            "origin only: no path, query, or fragment",
        ),
    ] {
        assert_eq!(normalize_callout_origin(raw).unwrap_err(), expected);
        assert!(normalize_callout_origin_quiet(raw).is_none());
        let mut config = plugin_config();
        config.callout_allowlist = vec![raw.to_string()];
        assert_eq!(config.validate().unwrap_err(), format!("calloutAllowlist: {expected}"));
        let original = serde_json::to_value(&config).unwrap();
        let resource: EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "wasm-redaction", "namespace": "default"},
            "spec": {"requestPlugins": [{"type": "Wasm", "config": original}]}
        }))
        .unwrap();
        let errors = resource.validate_plugins();
        assert_eq!(
            errors,
            vec![format!("requestPlugins[0] (Wasm): calloutAllowlist: {expected}")]
        );
        assert_eq!(serde_json::to_value(&config).unwrap(), original);
        assert_eq!(
            serde_json::to_value(&resource).unwrap()["spec"]["requestPlugins"][0]["config"]["calloutAllowlist"][0],
            raw
        );
    }
}

#[test]
fn explicit_response_hooks_validate() {
    let config: WasmConfig = serde_json::from_value(serde_json::json!({
        "artifactRefs": [{"name":"demo"}],
        "response": {"headers": true, "body": true, "trailers": true}
    }))
    .unwrap();
    assert!(config.response.enabled());
    assert!(config.validate().is_ok());
    assert!(serde_json::from_value::<WasmConfig>(serde_json::json!({
        "artifactRefs": [{"name":"demo"}], "response": {"header": true}
    }))
    .is_err());
}

#[test]
fn artifact_reference_transport_is_exclusive_ordered_and_owner_relative() {
    use serde_json::json;
    assert!(serde_json::from_str::<WasmConfig>(r#"[[{"name":"a"}]]"#).is_err());
    assert!(
        serde_json::from_str::<WasmConfig>(r#"{"artifactRefs":[{"name":"a"}],"artifactRefs":[{"name":"b"}]}"#).is_err()
    );
    let refs = json!([{"name":"b"},{"name":"a","namespace":"other"}]);
    let config: WasmConfig = serde_json::from_value(json!({"artifactRefs":refs})).unwrap();
    config.validate().unwrap();
    assert_eq!(config.artifact_keys("apps").unwrap(), ["apps/b", "other/a"]);
    let wire = serde_json::to_value(&config).unwrap();
    assert!(wire.get("source").is_none());
    assert_eq!(wire["artifactRefs"], refs);
    for bad in [
        json!({"artifactRefs":[]}),
        json!({"artifactRefs":[{"name":"a"},{"namespace":"apps","name":"a"}]}),
        json!({"artifactRefs":[{"name":"a","namespace":""}]}),
        json!({"artifactRefs":[{"name":"a/b"}]}),
        json!({"artifactRefs":[{"name":"a","refDenied":null}]}),
        json!({"artifactRefs":[{"name":"a"},{"name":"b"},{"name":"c"},{"name":"d"},{"name":"e"}]}),
        json!({"artifactRefs":refs,"sha256":"0".repeat(64)}),
        json!({"artifactRefs":refs,"source":{}}),
        json!({"artifactRefs":refs,"source":{"file":"demo"}}),
    ] {
        if let Ok(c) = serde_json::from_value::<WasmConfig>(bad.clone()) {
            assert!(c.validate().is_err() || c.artifact_keys("apps").is_err(), "{bad}");
        }
    }
}

#[test]
fn positional_wasm_artifact_envelope_remains_invalid_across_sync() {
    use serde_json::json;
    let mut resource: crate::EdgionConfigData = serde_json::from_value(json!({
        "metadata":{"namespace":"apps","name":"demo"},
        "spec":{"data":["WasmArtifact",{"source":{"file":"demo.wasm"}}]}
    }))
    .unwrap();
    for _ in 0..2 {
        assert!(!resource.spec.enable);
        assert!(matches!(resource.spec.data, crate::ConfigEntry::WasmArtifact(_)));
        assert!(!resource.validate_pre_parse().is_empty());
        let wire = serde_json::to_value(&resource).unwrap();
        assert!(!wire.to_string().contains("demo.wasm"));
        resource = serde_json::from_value(wire).unwrap();
    }
}

#[test]
fn wasm_artifact_invalidity_and_redaction_survive_transport() {
    use serde_json::json;
    let resource = |config: Value| {
        serde_json::from_value::<crate::EdgionConfigData>(json!({
            "metadata":{"namespace":"apps","name":"demo"},"spec":{"data":{"type":"WasmArtifact","config":config}}
        }))
        .unwrap()
    };
    let sha = "A".repeat(64);
    let reference = json!({"name":"download","key":"url"});
    let mut config = json!({"source":{"urlSecretRef":reference},"sha256":sha});
    let pending = resource(config.clone());
    assert!(pending.validate_pre_parse().is_empty());
    let crate::ConfigEntry::WasmArtifact(a) = &pending.spec.data else {
        panic!()
    };
    assert!(a.effective_url().is_err());
    config["source"]["resolvedUrl"] = json!("https://host/private?signature=hidden");
    let resolved = resource(config);
    let wire = serde_json::to_value(&resolved).unwrap();
    assert!(wire.to_string().contains("signature=hidden"));
    let synced: crate::EdgionConfigData = serde_json::from_value(wire).unwrap();
    let crate::ConfigEntry::WasmArtifact(a) = &synced.spec.data else {
        panic!()
    };
    assert_eq!(
        a.effective_url().unwrap().as_str(),
        "https://host/private?signature=hidden"
    );
    assert!(!format!("{synced:?}").contains("hidden"));
    {
        let _guard = crate::redact::AdminRedactGuard::new();
        let admin = serde_json::to_string(&synced).unwrap();
        assert!(admin.contains("urlSecretRef"));
        assert!(!admin.contains("private"));
    }
    let valid = resource(
        json!({"sha256":sha,"source":{"url":"HTTPS://host/private?signature=hidden",
        "fetch":{"authHeaderSecretRef":{"name":"token"},"resolvedAuthHeader":"Bearer sensitive"}}}),
    );
    assert_eq!(valid.validate_pre_parse(), Vec::<String>::new());
    assert!(serde_json::to_string(&valid).unwrap().contains("Bearer sensitive"));
    {
        let _guard = crate::redact::AdminRedactGuard::new();
        let admin = serde_json::to_string(&valid).unwrap();
        assert!(!admin.contains("sensitive") && !admin.contains("private"));
        assert!(!format!("{valid:?}").contains("hidden"));
    }
    for config in [
        json!({}),
        json!([{"file":"demo.wasm"},null]),
        json!({"source":["demo.wasm",null,null,null,null,null,null]}),
        json!({"source":{"oci":["registry.internal/module:1",null,null,null]}}),
        json!({"source":{"url":"https://host","fetch":[null,null,null,5000,null]},"sha256":sha}),
        json!({"source":{"url":"https://host","fetch":{"retry":[1,100]}},"sha256":sha}),
        json!({"source":{"url":"https://host","fetch":{"tls":[]}},"sha256":sha}),
        json!({"source":{"url":"https://host","fetch":{"tls":{"enabled":false,"validation":{"subjectAltNames":[{"type":"Hostname","hostname":"example.com","extra":1}]}}}},"sha256":sha}),
        json!({"source":{"url":"https://host","fetch":{"tls":{"enabled":false,"validation":{"subjectAltNames":[["Hostname","example.com",null]]}}}},"sha256":sha}),
        json!({"url":"https://host","sha256":sha}),
        json!({"source":{"oci":{"image":"repo.example/mod:v1","pullSecretRef":{"name":"pull","extra":true}}}}),
        json!({"source":{"url":"http://host"},"sha256":"not-a-digest"}),
        json!({"source":{"urlSecretRef":reference,"url":"https://host"},"sha256":sha}),
        json!({"source":{"urlSecretRef":reference},"sha256":"invalid"}),
        json!({"source":{"urlSecretRef":reference,"fetch":{"timeoutMs":0}},"sha256":sha}),
        json!({"source":{"urlSecretRef":{"name":"download"}},"sha256":sha}),
        json!({"source":{"urlSecretRef":{"name":"download","key":" "}},"sha256":sha}),
        json!({"source":{"urlSecretRef":{"name":"download","key":"url","extra":true}},"sha256":sha}),
        json!({"source":{"urlSecretRef":{"name":"download","kind":"ConfigMap","key":"url"}},"sha256":sha}),
        json!({"source":{"url":"http://host","unknown":true},"sha256":sha}),
        json!({"source":{"url":"http://host","fetch":{"authHeaderSecretRef":{"name":"auth"}}},"sha256":sha}),
        json!({"source":{"url":"http://host","fetch":{"tls":{"enabled":true}}},"sha256":sha}),
        json!({"source":{"url":"https://host","fetch":{"tls":{"enabled":true,"validation":{"hostname":"alternate.example.com"}}}},"sha256":sha}),
        json!({"source":{"url":"https://host","fetch":{"tls":{"enabled":true,"validation":{"subjectAltNames":[{"type":"Hostname","hostname":"alternate.example.com","extra":1}]}}}},"sha256":sha}),
        json!({"source":{"url":"https://user@host"},"sha256":sha}),
        json!({"source":{"url":"https://host/#a"},"sha256":sha}),
        json!({"source":{"url":"https:///no-authority"},"sha256":sha}),
        json!({"source":{"url":"file:///tmp/demo"},"sha256":sha}),
    ] {
        let invalid = resource(config.clone());
        assert!(!invalid.validate_pre_parse().is_empty(), "{config}");
        let synced: crate::EdgionConfigData = serde_json::from_value(serde_json::to_value(invalid).unwrap()).unwrap();
        assert!(!synced.validate_pre_parse().is_empty(), "{config}");
    }
}

#[test]
fn wasm_missing_or_mixed_selectors_preserve_invalid_entry_even_when_disabled() {
    use crate::EdgionPlugins;
    use serde_json::json;
    for enable in [true, false] {
        for config in [
            json!({}),
            json!([[{"name":"a"}]]),
            json!({"source":{"file":"example.wasm"}}),
            json!({"artifactRefs":[]}),
            json!({"artifactRefs":[{"name":"a"}],"sha256":"a".repeat(64)}),
            json!({"source":{"file":"example.wasm"},"artifactRefs":[{"name":"a"}]}),
        ] {
            let plugins: EdgionPlugins = serde_json::from_value(json!({
                "metadata":{"name":"example","namespace":"default"},
                "spec":{"requestPlugins":[{"type":"Wasm","enable":enable,"config":config}]}
            }))
            .unwrap();
            assert!(plugins.has_undecodable_plugin_config());
            let synced: EdgionPlugins = serde_json::from_value(serde_json::to_value(plugins).unwrap()).unwrap();
            assert!(synced.has_undecodable_plugin_config());
        }
    }
}
