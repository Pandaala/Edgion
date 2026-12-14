use super::*;

#[tokio::test]
async fn wasm_artifact_source_readers_and_edit_preserve_only_the_reference() {
    use crate::authz::{Authorizer, CenterPolicy};
    use crate::config::{FedAllowRule, FedRbacConfig};
    use axum::{
        body::{to_bytes, Body},
        http::Request,
        routing::get,
        Router,
    };
    use serde_json::{json, Value};
    use tower::ServiceExt;

    let (state, _dir) = super::update_identity_tests::make_fs_state().await;
    let reference = json!({"name":"download","key":"signed"});
    let kind = "EdgionConfigData";
    let mut doc = json!({"apiVersion":"edgion.io/v1","kind":kind,"metadata":{"name":"artifact","namespace":"apps"},
        "spec":{"data":{"type":"WasmArtifact","config":{"source":{"urlSecretRef":reference},"sha256":"a".repeat(64)}}}});
    let annotation = "kubectl.kubernetes.io/last-applied-configuration";
    doc["metadata"]["annotations"] = json!({(annotation):doc.to_string()});
    let create = |body: Value| {
        create_namespaced(
            State(state.clone()),
            Path((kind.into(), "apps".into())),
            body.to_string().into(),
        )
    };
    for source in [
        json!({"urlSecretRef":reference,"resolvedUrl":"https://host/private"}),
        json!({"url":"https://host/private","fetch":{"resolvedAuthHeader":"forged"}}),
        json!({"url":"https://host/private","fetch":{"tls":{"resolvedCaCertificates":[]}}}),
        json!({"url":"https://host/private","fetch":{"tls":{"resolvedClientCertificate":{}}}}),
        json!({"oci":{"image":"registry.internal/mod:v1","resolvedPullSecret":"forged"}}),
    ] {
        let mut forged = doc.clone();
        forged["spec"]["data"]["config"]["source"] = source;
        assert!(matches!(create(forged).await, Err(StatusCode::BAD_REQUEST)));
    }
    create(doc).await.unwrap();

    let az = Arc::new(Authorizer::new(CenterPolicy::from_config(&FedRbacConfig {
        allow: vec![FedAllowRule {
            verbs: vec!["get".into(), "list".into()],
            kinds: vec![kind.into()],
        }],
    })));
    let role = az.center_role();
    let router = Router::new()
        .route("/api/v1/namespaced/{kind}", get(list_all_namespaces))
        .route("/api/v1/namespaced/{kind}/{namespace}", get(list_namespaced))
        .route("/api/v1/namespaced/{kind}/{namespace}/{name}", get(get_namespaced))
        .route_layer(axum::middleware::from_fn_with_state(
            az,
            crate::api::authz_middleware::authz_layer,
        ))
        .layer(axum::Extension(role))
        .with_state(state.clone());
    for suffix in ["", "/apps", "/apps/artifact"] {
        let path = format!("/api/v1/namespaced/{kind}{suffix}");
        let response = router
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap();
        let mut item = if suffix.ends_with("artifact") {
            body
        } else {
            body["data"][0].clone()
        };
        assert_eq!(item["spec"]["data"]["config"]["source"]["urlSecretRef"], reference);
        assert!(!item.to_string().contains("resolvedUrl"));
        assert!(!item.to_string().contains("https://"));
        if suffix.ends_with("artifact") {
            item["spec"]["data"]["config"]["sha256"] = json!("b".repeat(64));
            let path = Path((kind.into(), "apps".into(), "artifact".into()));
            update_namespaced(State(state.clone()), path, HeaderMap::new(), item.to_string().into())
                .await
                .unwrap();
        }
    }
    let stored = state
        .conf_center()
        .get_source_one(kind, Some("apps"), "artifact")
        .await
        .unwrap();
    let stored: Value = yaml_serde::from_str(&stored).unwrap();
    assert_eq!(stored["spec"]["data"]["config"]["sha256"], "b".repeat(64));
    assert_eq!(stored["spec"]["data"]["config"]["source"]["urlSecretRef"], reference);
    assert!(!stored.to_string().contains("resolvedUrl"));
    assert!(!stored.to_string().contains("https://"));
}

#[test]
fn public_page_defaults_and_bounds_are_explicit() {
    assert_eq!(
        PaginationQuery::default().into_list_options().unwrap().unwrap().limit,
        10
    );
    for limit in [1, 10, 20, 50, 100] {
        assert_eq!(
            PaginationQuery {
                limit: Some(limit),
                continue_token: None
            }
            .into_list_options()
            .unwrap()
            .unwrap()
            .limit,
            limit
        );
    }
    for limit in [0, 101, u32::MAX] {
        assert_eq!(
            PaginationQuery {
                limit: Some(limit),
                continue_token: None
            }
            .into_list_options()
            .unwrap_err(),
            StatusCode::BAD_REQUEST
        );
    }
    for token in [String::new(), "x".repeat(8193)] {
        assert!(PaginationQuery {
            limit: None,
            continue_token: Some(token)
        }
        .into_list_options()
        .is_err());
    }
    for value in [
        serde_json::json!({"offset":1}),
        serde_json::json!({"filter":"x"}),
        serde_json::json!({"limit":-1}),
        serde_json::json!({"limit":"ten"}),
    ] {
        assert!(serde_json::from_value::<PaginationQuery>(value).is_err());
    }
}
