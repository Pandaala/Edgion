use super::edgion::*;
use std::collections::BTreeMap;

#[test]
fn typed_reads_borrow_only_the_registered_key() {
    let mut gateway: crate::Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "edge"}, "spec": {"gatewayClassName": "public", "listeners": []}
    }))
    .unwrap();
    assert_eq!(gateway.annotation(key::ENABLE_HTTP2), None);
    gateway.metadata.annotations = Some(BTreeMap::from([
        (ENABLE_HTTP2.into(), "off".into()),
        (DNS_LOOKUP_FAMILY.into(), "all".into()),
    ]));
    assert_eq!(gateway.annotation(key::ENABLE_HTTP2), Some("off"));
    assert_eq!(gateway.annotation(key::DNS_LOOKUP_FAMILY), Some("all"));
    let mut service = k8s_openapi::api::core::v1::Service::default();
    service.metadata.annotations = Some(BTreeMap::from([(DNS_LOOKUP_FAMILY.into(), "ipv4Only".into())]));
    assert_eq!(service.annotation(key::DNS_LOOKUP_FAMILY), Some("ipv4Only"));
}

fn check(kind: &str, key: &str, value: &str) -> Vec<String> {
    annotation_issues(kind, &BTreeMap::from([(key.into(), value.into())]))
}

#[test]
fn only_operator_annotations_are_scoped() {
    for key in [
        SYNC_VERSION,
        HOSTNAME_RESOLUTION,
        METRICS_TEST_KEY,
        FORCE_SYNC,
        "third.party/key",
    ] {
        assert!(check("HTTPRoute", key, "opaque").is_empty());
    }
    assert!(check("Gateway", ENABLE_HTTP2, "off").is_empty());
    assert_eq!(
        check("HTTPRoute", ENABLE_HTTP2, "off"),
        ["edgion.io/enable-http2 (unsupported resource)"]
    );
    assert_eq!(
        check("Gateway", "edgion.io/enable-htp2", "off"),
        ["edgion.io/enable-htp2 (unknown annotation)"]
    );
    assert!(check("TLSRoute", "edgion.io/log-label.team", "team").is_empty());
    assert!(check("EdgionTls", "edgion.io/log-label.team", "team").is_empty());
    assert!(!check("HTTPRoute", "edgion.io/log-label.team", "team").is_empty());
    assert!(!check("TLSRoute", LOG_LABEL_PREFIX, "team").is_empty());
    assert!(check("UDPRoute", EDGION_STREAM_PLUGINS, "test").is_empty());
    assert!(!check("TCPRoute", PROXY_PROTOCOL, "v2").is_empty());
}

#[test]
fn route_diagnostics_use_preparse_value_grammars() {
    for kind in ["HTTPRoute", "GRPCRoute"] {
        assert!(check(kind, RETRY_NON_IDEMPOTENT, "false").is_empty());
        assert_eq!(
            check(kind, RETRY_NON_IDEMPOTENT, "True"),
            ["edgion.io/retry-non-idempotent (invalid value)"]
        );
    }
    for (key, valid, invalid) in [
        (FORWARD_RAW_PATH, "true", "1"),
        (MIRROR_MAX_BUFFERED_BYTES, "1MiB", "bad-size"),
        (MIRROR_MAX_BUFFERED_CHUNKS, "1024", "1025"),
        (MIRROR_MAX_CONCURRENT, "65536", "0"),
        (MIRROR_CONNECT_TIMEOUT_MS, "100", "-1"),
        (MIRROR_WRITE_TIMEOUT_MS, "10", "invalid"),
        (MIRROR_CHANNEL_FULL_TIMEOUT_MS, "1001", "bad"),
        (MIRROR_LOG, "true", "TRUE"),
    ] {
        assert!(check("HTTPRoute", key, valid).is_empty(), "{key}");
        assert_eq!(check("HTTPRoute", key, invalid), [format!("{key} (invalid value)")]);
    }
}

#[test]
fn warnings_are_sorted_bounded_and_value_free() {
    let values = (0..13)
        .rev()
        .map(|i| (format!("edgion.io/key-{i:02}"), "private".into()))
        .collect();
    let issues = annotation_issues("Gateway", &values);
    assert_eq!(issues.len(), 11);
    assert_eq!(issues[0], "edgion.io/key-00 (unknown annotation)");
    assert_eq!(issues[10], "(+3 more)");
    assert!(!issues.join(", ").contains("private"));
    assert_eq!(
        check("Gateway", "edgion.io/invalid\nkey", "private"),
        ["edgion.io/<invalid-key> (unknown annotation)"]
    );
}
