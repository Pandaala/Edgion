use super::*;
use crate::conf_sync::ConfigClient;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt; // for `oneshot`

/// Token used by the admin-router shape tests. The admin router is now
/// auth-guarded, so these routing-presence tests configure a token and send
/// it on every request — letting the request reach (or miss) the route so we
/// assert routing, not auth. The probe router ignores the header.
const TEST_ADMIN_TOKEN: &str = "router-shape-test-admin-token-0123456789";

fn test_client() -> Arc<ConfigClient> {
    Arc::new(ConfigClient::new("test".to_string(), "test".to_string()))
}

async fn status_of(router: Router, path: &str) -> StatusCode {
    router
        .oneshot(
            Request::builder()
                .uri(path)
                .header(axum::http::header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn sync_status_reports_cached_kinds_on_authenticated_admin_route() {
    let sample = "A902806C-59A7-4855-8FEF-D0CB2220711E";
    let path = format!("/api/v1/sync-status?sample={sample}");
    let client = test_client();
    assert_eq!(
        status_of(create_probe_router(client.clone()), &path).await,
        StatusCode::NOT_FOUND
    );
    assert!(client.sync_snapshot(sample.to_string()).kinds.is_empty());
    client.set_required_kinds_for_readiness(&["Service".to_owned()]);
    let admin = create_admin_router_with_testing_mode(client.clone(), Some(TEST_ADMIN_TOKEN.to_string()), false);
    let request = Request::builder().uri(&path).body(Body::empty()).unwrap();
    let unauthorized = admin.clone().oneshot(request).await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(unauthorized.headers()[axum::http::header::CACHE_CONTROL], "no-store");
    for (router, uri, expected) in [
        (admin.clone(), "/api/v1/sync-status", StatusCode::BAD_REQUEST),
        (
            admin.clone(),
            "/api/v1/sync-status?sample=invalid",
            StatusCode::BAD_REQUEST,
        ),
        (
            create_admin_router_with_testing_mode(client, None, false),
            path.as_str(),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let request = Request::builder()
            .uri(uri)
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()[axum::http::header::CACHE_CONTROL], "no-store");
    }
    let response = admin
        .oneshot(
            Request::builder()
                .uri(&path)
                .header(axum::http::header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[axum::http::header::CACHE_CONTROL], "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), 16384).await.unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let data = &envelope["data"];
    assert_eq!(data["sample"], sample);
    assert_eq!(data["instance_id"], "test");
    assert_eq!(data["kinds"]["Service"]["state"], "syncing");
    assert!(data["kinds"].get("HTTPRoute").is_none());
    assert!(data["kinds"].get("Secret").is_none());
}

#[tokio::test]
async fn probe_router_serves_health_and_ready() {
    let r = create_probe_router(test_client());
    assert_eq!(status_of(r.clone(), "/health").await, StatusCode::OK);
    let ready = status_of(r, "/ready").await;
    assert!(ready == StatusCode::OK || ready == StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn policy_fatal_overrides_ready_config_cache() {
    assert_eq!(readiness_status(true, false, false), StatusCode::OK);
    assert_eq!(readiness_status(true, true, false), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(readiness_status(false, false, false), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(readiness_status(true, false, true), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn admin_router_drops_health_and_ready_but_keeps_configclient() {
    let r = create_admin_router(test_client(), Some(TEST_ADMIN_TOKEN.to_string()));
    assert_eq!(status_of(r.clone(), "/health").await, StatusCode::NOT_FOUND);
    assert_eq!(status_of(r.clone(), "/ready").await, StatusCode::NOT_FOUND);
    assert_eq!(status_of(r, "/configclient/httproute/list").await, StatusCode::OK);
}

#[tokio::test]
async fn admin_router_drops_server_info_keeps_configclient() {
    // Production admin router (integration testing mode off in unit tests):
    // server-info is testing-only and must be absent; /configclient stays mounted.
    let r = create_admin_router(test_client(), Some(TEST_ADMIN_TOKEN.to_string()));
    assert_eq!(status_of(r.clone(), "/api/v1/server-info").await, StatusCode::NOT_FOUND);
    assert_eq!(status_of(r, "/configclient/httproute/list").await, StatusCode::OK);
}

#[tokio::test]
async fn admin_router_excludes_access_log_backfill() {
    for testing in [false, true] {
        let router = create_admin_router_with_testing_mode(test_client(), Some(TEST_ADMIN_TOKEN.into()), testing);
        let request = Request::post("/api/v1/access-log/backfill")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {TEST_ADMIN_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(router.oneshot(request).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn service_membership_requires_authenticated_testing_admin() {
    let path = "/api/v1/testing/services/router-shape-test/absent/ports/80/ready-endpoints";
    let client = test_client();
    let admin = |mode| create_admin_router_with_testing_mode(client.clone(), Some(TEST_ADMIN_TOKEN.into()), mode);
    assert_eq!(
        status_of(create_probe_router(client.clone()), path).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(status_of(admin(false), path).await, StatusCode::NOT_FOUND);
    let request = Request::builder().uri(path).body(Body::empty()).unwrap();
    assert_eq!(
        admin(true).oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(status_of(admin(true), path).await, StatusCode::CONFLICT);
}

#[cfg(feature = "wasm")]
#[test]
fn wasm_plugin_status_resolves_only_unique_default_owners() {
    let mut sources = std::collections::HashMap::new();
    let key = "default/example";
    let status =
        |map: &std::collections::HashMap<_, _>| wasm_plugin_source(map, key).map(|p| p.metadata.namespace.clone());
    assert_eq!(status(&sources), Err("Missing"));
    let mut plugin = edgion_resources::EdgionPlugins::new("example", Default::default());
    sources.insert("example".to_string(), Arc::new(plugin.clone()));
    assert_eq!(status(&sources), Ok(None));
    plugin.metadata.namespace = Some("default".into());
    sources.insert(key.into(), Arc::new(plugin));
    assert_eq!(status(&sources), Err("Ambiguous"));
    sources.remove("example");
    assert_eq!(status(&sources), Ok(Some("default".into())));
}

#[tokio::test]
async fn certificate_diagnostic_routes_require_bearer_and_reject_bad_queries() {
    let admin = create_admin_router_with_testing_mode(test_client(), Some(TEST_ADMIN_TOKEN.to_string()), false);
    let base = "/api/v1/diagnostics/certificates";
    for path in [base.to_owned(), format!("{base}/test/leaf")] {
        let request = Request::builder().uri(&path).body(Body::empty()).unwrap();
        let response = admin.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[axum::http::header::CACHE_CONTROL], "no-store");
        assert_eq!(
            status_of(create_probe_router(test_client()), &path).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(status_of(admin.clone(), &path).await, StatusCode::OK);
    }
    for suffix in ["?name=leaf", "?offset=bad", "?limit=0", "/test/leaf?namespace=other"] {
        assert_eq!(
            status_of(admin.clone(), &format!("{base}{suffix}")).await,
            StatusCode::BAD_REQUEST
        );
    }
}
