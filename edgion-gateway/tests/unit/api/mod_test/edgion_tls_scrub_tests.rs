use super::*;
use edgion_resources::resources::common::SecretObjectReference;
use edgion_resources::resources::edgion_tls::{ClientAuthConfig, ClientAuthMode, EdgionTls, EdgionTlsSpec};
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::ByteString;
use kube::api::ObjectMeta;
use std::collections::BTreeMap;

/// Build a `Secret` carrying a fake `tls.key` private key, mirroring what the
/// Controller resolves into the gateway cache.
fn tls_secret(key_bytes: &[u8]) -> Secret {
    let mut data = BTreeMap::new();
    data.insert("tls.crt".to_string(), ByteString(b"cert".to_vec()));
    data.insert("tls.key".to_string(), ByteString(key_bytes.to_vec()));
    Secret {
        data: Some(data),
        ..Default::default()
    }
}

fn edgion_tls_with_secrets() -> EdgionTls {
    EdgionTls {
        metadata: ObjectMeta {
            name: Some("tls-cert".to_string()),
            namespace: Some("default".to_string()),
            ..Default::default()
        },
        spec: EdgionTlsSpec {
            current_status: None,
            parent_refs: None,
            hosts: vec!["example.com".to_string()],
            secret_ref: SecretObjectReference {
                group: None,
                kind: None,
                name: "tls-cert".to_string(),
                namespace: None,
            },
            client_auth: Some(ClientAuthConfig {
                mode: ClientAuthMode::Mutual,
                ca_secret_ref: None,
                verify_depth: 1,
                ca_secret: Some(tls_secret(b"CA-PRIVATE-KEY")),
                allowed_sans: None,
                allowed_cns: None,
            }),
            min_tls_version: None,
            ciphers: None,
            secret: Some(tls_secret(b"LEAF-PRIVATE-KEY")),
            resolved_listeners: None,
            resolved_listener_attachments: None,
            resolved_log_labels: None,
        },
        status: None,
    }
}

/// The admin API must redact resolved private-key material, whether listed or
/// fetched by name. Both `spec.secret` (leaf key) and `spec.client_auth.ca_secret`
/// (mTLS CA key) must serialize as `"[redacted]"` through the guarded path.
#[test]
fn admin_serialization_redacts_private_keys() {
    let rt = tokio::runtime::Runtime::new().expect("create tokio runtime");
    let _enter = rt.enter();
    let client = ConfigClient::new("cid".to_string(), "cname".to_string());
    client.edgion_tls().reset(vec![edgion_tls_with_secrets()], 1);

    // List path: guard lives inside list_client_resources.
    let list = list_client_resources(&client, ResourceKind::EdgionTls);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["spec"]["secret"], "[redacted]", "leaf key not redacted");
    assert_eq!(
        list[0]["spec"]["clientAuth"]["caSecret"], "[redacted]",
        "CA key not redacted"
    );
    let serialized = serde_json::to_string(&list[0]).unwrap();
    assert!(!serialized.contains("tls.key"), "tls.key leaked: {serialized}");

    // Get-by-name path reuses list_client_resources, so the same guard applies.
    let got = get_client_resource(&client, ResourceKind::EdgionTls, Some("default"), "tls-cert")
        .expect("resource should be found");
    assert_eq!(got["spec"]["secret"], "[redacted]", "leaf key not redacted via get");
    assert_eq!(
        got["spec"]["clientAuth"]["caSecret"], "[redacted]",
        "CA key not redacted via get"
    );

    // Non-secret fields must survive so the endpoint stays useful.
    assert_eq!(got["spec"]["hosts"][0], "example.com");
}

#[tokio::test]
async fn configclient_gets_redact_only_the_admin_view() {
    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request, StatusCode};
    use tower::ServiceExt;

    const TOKEN: &str = "configclient-test-token-0123456789";
    async fn get(router: &Router, uri: &str) -> serde_json::Value {
        let request = Request::builder()
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 16384).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    let client = Arc::new(ConfigClient::new("cid".into(), "cname".into()));
    client.edgion_tls().reset(vec![edgion_tls_with_secrets()], 1);
    let router = create_admin_router_with_testing_mode(client.clone(), Some(TOKEN.into()), false);
    let list = get(&router, "/configclient/edgiontls/list").await;
    assert_eq!(list["count"], 1);
    let named = get(&router, "/configclient/edgiontls?namespace=default&name=tls-cert").await;
    assert_eq!(named["data"], list["data"][0]);
    assert_eq!(named["data"]["spec"]["secret"], "[redacted]");
    assert_eq!(named["data"]["spec"]["clientAuth"]["caSecret"], "[redacted]");
    for query in [
        "namespace=default&name=missing",
        "namespace=other&name=tls-cert",
        "namespace=default",
    ] {
        let missing = get(&router, &format!("/configclient/edgiontls?{query}")).await;
        assert_eq!(missing["success"], false);
        assert!(missing.get("data").is_none());
    }

    // The same cached resource still serializes with its real fields outside the admin scope.
    let snapshot = client.edgion_tls().list_owned();
    assert_eq!(snapshot.sync_version, 1);
    let sync = serde_json::to_value(&snapshot.data[0]).unwrap();
    assert_eq!(
        sync["spec"]["secret"],
        serde_json::to_value(tls_secret(b"LEAF-PRIVATE-KEY")).unwrap()
    );
    assert_eq!(
        sync["spec"]["clientAuth"]["caSecret"],
        serde_json::to_value(tls_secret(b"CA-PRIVATE-KEY")).unwrap()
    );
}
