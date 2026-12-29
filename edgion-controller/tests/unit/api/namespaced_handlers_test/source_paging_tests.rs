use super::*;

#[tokio::test]
async fn secret_views_keep_versions_across_http_list_pages() {
    let (state, _dir) = super::update_identity_tests::make_fs_state().await;
    for (name, version) in [("first", "41"), ("second", "42")] {
        let source = serde_json::json!({"apiVersion":"v1","kind":"Secret",
            "metadata":{"namespace":"apps","name":name,"resourceVersion":version},
            "data":{"key":"YWJj"}});
        state
            .conf_center()
            .set_one("Secret", Some("apps"), name, source.to_string())
            .await
            .unwrap();
    }
    let mut cursor = None;
    let mut seen = std::collections::BTreeSet::new();
    for page in 0..2 {
        let result = list_namespaced(
            State(state.clone()),
            Path(("Secret".into(), "apps".into())),
            Query(PaginationQuery {
                limit: Some(1),
                continue_token: cursor,
            }),
        )
        .await
        .unwrap()
        .0;
        let items = result.data.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["data"]["key"], "[redacted]");
        assert_eq!(items[0]["redacted"], true);
        seen.insert(items[0]["metadata"]["resourceVersion"].as_str().unwrap().to_owned());
        cursor = result.continue_token;
        assert_eq!(cursor.is_some(), page == 0);
    }
    assert_eq!(
        seen,
        std::collections::BTreeSet::from(["41".to_owned(), "42".to_owned()])
    );
}

#[tokio::test]
async fn secret_views_preserve_versions_without_exposing_or_overwriting_values() {
    use edgion_resources::ResourceKind;
    use serde_json::{json, Value};
    let (state, _dir) = super::update_identity_tests::make_fs_state().await;
    let center = state.conf_center();
    let path = || Path(("Secret".into(), "apps".into(), "sample".into()));
    let kind = ResourceKind::Secret;
    for version in ["41", "42"] {
        let source = json!({
            "apiVersion":"v1", "kind":"Secret", "type":"Opaque",
            "metadata":{"namespace":"apps","name":"sample","resourceVersion":version,"uid":"fixed",
                "annotations":{"kubectl.kubernetes.io/last-applied-configuration":"private","custom":"private"},
                "labels":{"custom":"private"}},
            "data":{"token":"YWJj"}, "stringData":{"other":"private"}, "extra":"private"
        });
        center
            .set_one("Secret", Some("apps"), "sample", source.to_string())
            .await
            .unwrap();
        let read = || center.get_source_one("Secret", Some("apps"), "sample");
        let before = read().await.unwrap();
        let view = get_namespaced(State(state.clone()), path()).await.unwrap().0;
        assert_eq!(
            view,
            json!({
                "apiVersion":"v1","kind":"Secret","type":"Opaque","redacted":true,
                "metadata":{"namespace":"apps","name":"sample","resourceVersion":version,"uid":"fixed"},
                "data":{"token":"[redacted]"},"stringData":{"other":"[redacted]"}
            })
        );
        for items in [
            state.center_list_resources(kind, None).await.unwrap().0,
            state
                .center_list_resources_namespaced(kind, "apps", None)
                .await
                .unwrap()
                .0,
        ] {
            assert_eq!(items.as_slice(), std::slice::from_ref(&view));
        }
        for keys in [
            state.center_list_keys(kind, None).await.unwrap().0,
            state.center_list_keys_namespaced(kind, "apps", None).await.unwrap().0,
        ] {
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0].metadata.resource_version.as_deref(), Some(version));
            assert!(keys[0].metadata.annotations.is_empty());
            assert!(keys[0].metadata.labels.is_empty());
        }
        for body in [
            view,
            json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":"sample"},"stringData":{"other":"[redacted]"}}),
            json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":"sample"},"redacted":true}),
        ] {
            let bytes = Bytes::from(body.to_string());
            assert_eq!(
                update_namespaced(State(state.clone()), path(), HeaderMap::new(), bytes.clone())
                    .await
                    .err(),
                Some(StatusCode::BAD_REQUEST)
            );
            assert_eq!(
                create_namespaced(State(state.clone()), Path(("Secret".into(), "apps".into())), bytes)
                    .await
                    .err(),
                Some(StatusCode::BAD_REQUEST)
            );
        }
        assert_eq!(read().await.unwrap(), before);
        let raw: Value = edgion_resources::yaml::from_str(&before).unwrap();
        assert_eq!(raw["data"]["token"], "YWJj");
    }
}

#[test]
fn secret_views_drop_malformed_payloads_and_leave_other_kinds_alone() {
    use crate::api::secret_view;
    use edgion_resources::ResourceKind;
    use serde_json::json;
    let value =
        json!({"metadata":{"name":"sample"},"data":"private","stringData":["private"],"type":{"extra":"private"}});
    assert_eq!(secret_view::project(ResourceKind::ConfigMap, value.clone()), value);
    assert_eq!(
        secret_view::project(ResourceKind::Secret, value),
        json!({"metadata":{"name":"sample"},"redacted":true})
    );
}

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
    let stored: Value = edgion_resources::yaml::from_str(&stored).unwrap();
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
