use super::*;
use axum::{body::Body, routing::get, Router};
use http::{Request, StatusCode};
use std::sync::Arc;
use tower::ServiceExt;

use crate::api::cli_token_middleware::cli_token_pre_authn;
use crate::authz::{sha256_hex, Authorizer, CenterPolicy, CliTokenEntry, Role};
use crate::config::{FedAllowRule, FedRbacConfig};

/// Router with an outer layer injecting `role`, and `authz_layer` as a
/// route_layer (so it only fires on matched routes, not the fallback).
fn test_router(role: Role, authorizer: Arc<Authorizer>) -> Router {
    Router::new()
        .route("/api/v1/cluster/{kind}", get(|| async { "ok" }))
        .route("/health", get(|| async { "ok" }))
        .route_layer(axum::middleware::from_fn_with_state(authorizer.clone(), authz_layer))
        .layer(axum::middleware::from_fn(
            move |mut req: Request<Body>, next: axum::middleware::Next| {
                let role = role.clone();
                async move {
                    req.extensions_mut().insert(role);
                    next.run(req).await
                }
            },
        ))
}

/// Router with NO role injected — only `authz_layer`. Simulates an
/// unauthenticated request reaching authz.
fn test_router_no_role(authorizer: Arc<Authorizer>) -> Router {
    Router::new()
        .route("/api/v1/cluster/{kind}", get(|| async { "ok" }))
        .route("/health", get(|| async { "ok" }))
        .route("/api/v1/auth/status", get(|| async { "ok" }))
        .route_layer(axum::middleware::from_fn_with_state(authorizer, authz_layer))
}

fn center_policy_list_httproute() -> Arc<Authorizer> {
    Arc::new(Authorizer::new(CenterPolicy::from_config(&FedRbacConfig {
        allow: vec![FedAllowRule {
            verbs: vec!["list".into()],
            kinds: vec!["HTTPRoute".into()],
        }],
    })))
}

async fn status_of(router: Router, method: &str, uri: &str, bearer: Option<&str>) -> StatusCode {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = bearer {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    router.oneshot(b.body(Body::empty()).unwrap()).await.unwrap().status()
}

#[tokio::test]
async fn center_config_data_writes_require_explicit_grants() {
    use axum::routing::{post, put};
    let writes = FedRbacConfig {
        allow: vec![FedAllowRule {
            verbs: vec!["create".into(), "update".into(), "delete".into()],
            kinds: vec!["EdgionConfigData".into()],
        }],
    };
    for (rbac, expected) in [(None, StatusCode::FORBIDDEN), (Some(&writes), StatusCode::OK)] {
        let az = Arc::new(Authorizer::new(CenterPolicy::for_center(rbac)));
        let app = Router::new()
            .route("/api/v1/namespaced/{kind}/{namespace}", post(|| async { "ok" }))
            .route(
                "/api/v1/namespaced/{kind}/{namespace}/{name}",
                put(|| async { "ok" }).delete(|| async { "ok" }).get(|| async { "ok" }),
            )
            .route("/api/v1/access", get(|| async { "ok" }))
            .route_layer(axum::middleware::from_fn_with_state(az.clone(), authz_layer))
            .layer(axum::middleware::from_fn_with_state(az, inject_center_identity));
        let collection = "/api/v1/namespaced/EdgionConfigData/ops";
        let item = format!("{collection}/policy");
        assert_eq!(status_of(app.clone(), "POST", collection, None).await, expected);
        for method in ["PUT", "DELETE"] {
            assert_eq!(status_of(app.clone(), method, &item, None).await, expected);
        }
        assert_eq!(status_of(app.clone(), "GET", &item, None).await, StatusCode::FORBIDDEN);
        assert_eq!(status_of(app, "GET", "/api/v1/access", None).await, StatusCode::OK);
    }
}

/// A Restricted role with an empty (deny-all) policy must get 403.
#[tokio::test]
async fn center_denied_without_grant() {
    let az = Arc::new(Authorizer::new(CenterPolicy::deny_all()));
    let r = test_router(az.center_role(), az);
    assert_eq!(
        status_of(r, "GET", "/api/v1/cluster/HTTPRoute", None).await,
        StatusCode::FORBIDDEN
    );
}

/// A Restricted role with a matching grant must be allowed.
#[tokio::test]
async fn center_allowed_with_grant() {
    let az = center_policy_list_httproute();
    let r = test_router(az.center_role(), az);
    assert_eq!(
        status_of(r, "GET", "/api/v1/cluster/HTTPRoute", None).await,
        StatusCode::OK
    );
}

/// Skip-set paths must always pass through regardless of role or policy.
#[tokio::test]
async fn health_is_never_denied() {
    let az = Arc::new(Authorizer::new(CenterPolicy::deny_all()));
    let r = test_router(az.center_role(), az);
    assert_eq!(status_of(r, "GET", "/health", None).await, StatusCode::OK);
}

/// An unauthenticated request (no `Role` injected) to a business route is
/// 401 (no/unknown token) by authz_layer — there is no allow-all fallback.
#[tokio::test]
async fn no_role_is_unauthorized() {
    let az = Arc::new(Authorizer::new(CenterPolicy::deny_all()));
    let r = test_router_no_role(az);
    assert_eq!(
        status_of(r, "GET", "/api/v1/cluster/HTTPRoute", None).await,
        StatusCode::UNAUTHORIZED
    );
}

/// Static public paths (probes, /api/v1/auth/status) pass authz with no role.
#[tokio::test]
async fn public_paths_pass_without_role() {
    let az = Arc::new(Authorizer::new(CenterPolicy::deny_all()));
    assert_eq!(
        status_of(test_router_no_role(az.clone()), "GET", "/health", None).await,
        StatusCode::OK
    );
    assert_eq!(
        status_of(test_router_no_role(az), "GET", "/api/v1/auth/status", None).await,
        StatusCode::OK
    );
}

/// End-to-end token authn → authz: a valid cli token is granted/denied per
/// its policy; an unknown/absent token is role-less and denied (403).
#[tokio::test]
async fn e2e_token_authn_then_authz() {
    let az = Arc::new(Authorizer::new(CenterPolicy::deny_all()));
    let p = CenterPolicy::from_config(&FedRbacConfig {
        allow: vec![FedAllowRule {
            verbs: vec!["list".into()],
            kinds: vec!["HTTPRoute".into()],
        }],
    });
    let mut m = std::collections::HashMap::new();
    m.insert(
        sha256_hex("tok1"),
        CliTokenEntry {
            name: "bot".into(),
            policy: Arc::new(p),
        },
    );
    az.apply(CenterPolicy::deny_all(), m);

    let app = Router::new()
        .route("/api/v1/cluster/{kind}", get(|| async { "ok" }))
        .route_layer(axum::middleware::from_fn_with_state(az.clone(), authz_layer))
        .layer(axum::middleware::from_fn_with_state(az.clone(), cli_token_pre_authn));

    // (1) granted: token policy permits list HTTPRoute.
    assert_eq!(
        status_of(app.clone(), "GET", "/api/v1/cluster/HTTPRoute", Some("tok1")).await,
        StatusCode::OK
    );
    // (2) denied by policy: valid token, but list Secret is not granted.
    assert_eq!(
        status_of(app.clone(), "GET", "/api/v1/cluster/Secret", Some("tok1")).await,
        StatusCode::FORBIDDEN
    );
    // (3) no token: role-less → 401 (unauthenticated).
    assert_eq!(
        status_of(app, "GET", "/api/v1/cluster/HTTPRoute", None).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn source_count_authorization_runs_before_the_source_handler() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for (verb, kind, expected) in [
        ("list", "HTTPRoute", StatusCode::OK),
        ("list", "Secret", StatusCode::FORBIDDEN),
        ("list-keys", "HTTPRoute", StatusCode::FORBIDDEN),
    ] {
        let az = Arc::new(Authorizer::new(CenterPolicy::from_config(&FedRbacConfig {
            allow: vec![FedAllowRule {
                verbs: vec![verb.into()],
                kinds: vec!["HTTPRoute".into()],
            }],
        })));
        let role = az.center_role();
        let hits = Arc::new(AtomicUsize::new(0));
        let handler_hits = hits.clone();
        let router = Router::new()
            .route(
                "/api/v1/count/namespaced/{kind}",
                get(move || {
                    let hits = handler_hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::Relaxed);
                        "count"
                    }
                }),
            )
            .route_layer(axum::middleware::from_fn_with_state(az, authz_layer))
            .layer(axum::middleware::from_fn(
                move |mut request: Request<Body>, next: axum::middleware::Next| {
                    let role = role.clone();
                    async move {
                        request.extensions_mut().insert(role);
                        next.run(request).await
                    }
                },
            ));
        assert_eq!(
            status_of(router, "GET", &format!("/api/v1/count/namespaced/{kind}"), None).await,
            expected
        );
        assert_eq!(hits.load(Ordering::Relaxed), usize::from(expected == StatusCode::OK));
    }
}

#[test]
fn certificate_routes_enforce_secret_verbs_and_read_the_observed_runtime() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(check_certificate_routes());
}

async fn check_certificate_routes() {
    use crate::conf_mgr::{ConfCenterConfig, ConfMgr, FileSystemConfig, SchemaValidator};
    let tmp = tempfile::tempdir().unwrap();
    let config = FileSystemConfig::new(tmp.path().to_path_buf()).with_controller_name("edgion.io/gateway-controller");
    let mgr = Arc::new(ConfMgr::create(ConfCenterConfig::FileSystem(config)).await.unwrap());
    let base = crate::api::create_admin_router(mgr.clone(), Arc::new(SchemaValidator::empty()));
    let router = |verb: &str, kind: &str| {
        let az = Arc::new(Authorizer::new(CenterPolicy::from_config(&FedRbacConfig {
            allow: vec![FedAllowRule {
                verbs: vec![verb.into()],
                kinds: vec![kind.into()],
            }],
        })));
        base.clone()
            .route_layer(axum::middleware::from_fn_with_state(az.clone(), authz_layer))
            .layer(axum::Extension(az.center_role()))
    };
    let list = "/api/v1/diagnostics/certificates";
    let get = "/api/v1/diagnostics/certificates/default/site";
    for (verb, kind, can_list, can_get) in [
        ("diagnostics", "*", false, false),
        ("get", "Secret", false, true),
        ("list", "Secret", true, false),
        ("get", "Gateway", false, false),
    ] {
        for (uri, allowed) in [(list, can_list), (get, can_get)] {
            assert_eq!(
                status_of(router(verb, kind), "GET", uri, None).await,
                if allowed {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::FORBIDDEN
                },
                "{verb} {kind} {uri}"
            );
        }
    }
    for (verb, uri) in [
        ("get", format!("{get}?namespace=other")),
        ("list", format!("{list}?name=site")),
        ("list", format!("{list}?limit=0")),
        ("get", format!("{get}?raw=true")),
    ] {
        assert_eq!(
            status_of(router(verb, "Secret"), "GET", &uri, None).await,
            StatusCode::BAD_REQUEST
        );
    }

    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["site.example.com".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let doc = serde_json::json!({
        "apiVersion":"v1","kind":"Secret","metadata":{"namespace":"default","name":"site"},
        "type":"kubernetes.io/tls","stringData":{"tls.crt":cert.pem(),"tls.key":key.serialize_pem(),"password":"private-sentinel"}
    });
    std::fs::write(
        tmp.path().join("Secret_default_site.yaml"),
        serde_saphyr::to_string(&doc).unwrap(),
    )
    .unwrap();
    let shutdown = crate::conf_mgr::ShutdownHandle::new();
    let lifecycle = {
        let shutdown = shutdown.clone();
        let mgr = mgr.clone();
        tokio::spawn(async move { mgr.start_with_shutdown(shutdown).await })
    };
    let timeout = std::time::Duration::from_secs(10);
    tokio::time::timeout(timeout, async {
        while !mgr.is_ready() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for (verb, uri) in [("list", list), ("get", get)] {
        let response = router(verb, "Secret")
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(
            !text.contains("private-sentinel") && !text.contains("PRIVATE KEY") && !text.contains("BEGIN CERTIFICATE")
        );
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["data"]["role"], "Controller");
        let row = &body["data"]["items"][0];
        assert_eq!(row["state"], "Observed");
        assert_eq!(row["certificate"]["dnsNames"][0], "site.example.com");
        assert_eq!(row["keyMatchesCertificate"], true);
    }
    let state = crate::api::build_admin_state(mgr.clone(), Arc::new(SchemaValidator::empty()));
    let observed = state.config_sync_server().unwrap();
    assert!(state.ensure_current_server(&observed).is_ok());
    let other = Arc::new(crate::conf_sync::conf_server::ConfigSyncServer::new());
    assert_eq!(
        state.ensure_current_server(&other),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    // Occupy the sole blocking worker until the request's generation has retired.
    let (started, running) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let blocker = tokio::task::spawn_blocking(move || {
        started.send(()).unwrap();
        wait.recv_timeout(timeout).unwrap();
    });
    running.await.unwrap();
    let mut pending = std::pin::pin!(status_of(router("get", "Secret"), "GET", get, None));
    assert!(futures::poll!(&mut pending).is_pending());
    shutdown.shutdown();
    tokio::time::timeout(timeout, async {
        while state.config_sync_server().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    release.send(()).unwrap();
    blocker.await.unwrap();
    assert_eq!(
        tokio::time::timeout(timeout, pending).await.unwrap(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    tokio::time::timeout(timeout, lifecycle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        state.ensure_current_server(&observed),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        status_of(router("get", "Secret"), "GET", get, None).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
}
