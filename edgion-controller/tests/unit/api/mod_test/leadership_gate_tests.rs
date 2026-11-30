use super::*;
use crate::conf_mgr::conf_center::traits::LeadershipStatus;
use crate::conf_mgr::{ConfCenterConfig, ConfMgr, FileSystemConfig, SchemaValidator};
use tower::ServiceExt;

#[test]
fn follower_rejects_business_paths_with_leader_addr() {
    let status = LeadershipStatus::Follower {
        leader_admin_addr: Some("10.0.0.11:8080".to_string()),
    };
    for path in [
        "/api/v1/cluster/EdgionTls",
        "/api/v1/namespaced/HTTPRoute/default",
        "/api/v1/server-info",
        "/api/v1/sync-status",
        "/configserver/HTTPRoute/list",
    ] {
        let (code, body) = not_leader_rejection(&status, path).expect("business path must be rejected");
        assert_eq!(code, StatusCode::CONFLICT, "{path}");
        assert_eq!(body["error"], "not leader");
        assert_eq!(body["leader"], "10.0.0.11:8080");
    }
}

#[test]
fn follower_without_known_leader_rejects_with_null_leader() {
    let status = LeadershipStatus::Follower {
        leader_admin_addr: None,
    };
    let (code, body) = not_leader_rejection(&status, "/api/v1/server-info").expect("rejected");
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(body["leader"].is_null(), "unknown leader must serialize as null");
}

#[test]
fn follower_keeps_public_paths_open() {
    let status = LeadershipStatus::Follower {
        leader_admin_addr: Some("10.0.0.11:8080".to_string()),
    };
    for path in ["/health", "/ready", "/metrics", "/api/v1/auth/status"] {
        assert!(
            not_leader_rejection(&status, path).is_none(),
            "{path} must stay open on a standby"
        );
    }
}

#[test]
fn leader_and_not_applicable_pass_everything() {
    for status in [LeadershipStatus::Leader, LeadershipStatus::NotApplicable] {
        assert!(not_leader_rejection(&status, "/api/v1/server-info").is_none());
        assert!(not_leader_rejection(&status, "/api/v1/cluster/EdgionTls").is_none());
    }
}

/// S3/S4 zero-impact guard: a FileSystem-backed ConfMgr (leadership
/// `NotApplicable`) must never see a 409 from the gate on the full router.
#[tokio::test]
async fn gate_is_passthrough_when_not_applicable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let conf_mgr = Arc::new(
        ConfMgr::create(ConfCenterConfig::FileSystem(
            FileSystemConfig::new(tmp.path().to_path_buf()).with_controller_name("edgion.io/gateway-controller"),
        ))
        .await
        .expect("ConfMgr::create"),
    );
    assert_eq!(conf_mgr.leadership_status(), LeadershipStatus::NotApplicable);

    let router = create_admin_router(conf_mgr, Arc::new(SchemaValidator::empty()));

    let removed = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/v1/reload")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::NOT_FOUND);

    let resp = router
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/v1/server-info")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(
        resp.status(),
        StatusCode::CONFLICT,
        "NotApplicable must disable the not-leader gate"
    );
}

#[tokio::test]
async fn sync_status_validates_sample_and_requires_a_published_generation() {
    let tmp = tempfile::tempdir().unwrap();
    let config = FileSystemConfig::new(tmp.path().to_path_buf()).with_controller_name("edgion.io/gateway-controller");
    let manager = Arc::new(ConfMgr::create(ConfCenterConfig::FileSystem(config)).await.unwrap());
    let router = create_admin_router(manager, Arc::new(SchemaValidator::empty()))
        .layer(axum::middleware::from_fn(cache_control_no_store_middleware));

    for (query, expected_status) in [
        ("", StatusCode::BAD_REQUEST),
        ("?sample=invalid", StatusCode::BAD_REQUEST),
        (
            "?sample=a902806c-59a7-4855-8fef-d0cb2220711e",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let request = axum::http::Request::builder()
            .uri(format!("/api/v1/sync-status{query}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected_status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}
