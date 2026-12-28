use super::*;
use edgion_resources::resources::common::SecretObjectReference;
use edgion_resources::resources::edgion_plugins::ResolvedCredentialInjector;

fn config(target: CredentialInjectionTarget, credential: Option<&str>) -> CredentialInjectorConfig {
    CredentialInjectorConfig {
        credential_ref: SecretObjectReference {
            group: None,
            kind: None,
            name: "provider-token".to_string(),
            namespace: None,
        },
        target,
        resolved_credential: credential.map(|value| ResolvedCredentialInjector {
            value: value.to_string(),
            valid_until: None,
        }),
    }
}

#[test]
fn construction_requires_valid_resolved_material() {
    assert!(CredentialInjector::create(&config(CredentialInjectionTarget::Bearer, None)).is_none());

    let oversized = "x".repeat(CREDENTIAL_INJECTOR_FINAL_VALUE_MAX_LEN);
    assert!(CredentialInjector::create(&config(CredentialInjectionTarget::Bearer, Some(&oversized))).is_none());

    let exact = "x".repeat(CREDENTIAL_INJECTOR_FINAL_VALUE_MAX_LEN - "Bearer ".len());
    assert!(CredentialInjector::create(&config(CredentialInjectionTarget::Bearer, Some(&exact))).is_some());
}

#[test]
fn sensitive_header_value_reuses_the_input_buffer() {
    let mut raw_value = BytesMut::with_capacity(32);
    raw_value.extend_from_slice(b"Bearer private-token");
    let input_ptr = raw_value.as_ptr();

    let value = sensitive_header_value(raw_value).unwrap();

    assert_eq!(value.as_bytes().as_ptr(), input_ptr);
    assert_eq!(value.as_bytes(), b"Bearer private-token");
    assert!(value.is_sensitive());
    assert_eq!(format!("{value:?}"), "Sensitive");
}

#[test]
fn construction_rejects_invalid_or_expired_managed_deadlines() {
    let mut invalid = config(CredentialInjectionTarget::Bearer, Some("secret"));
    invalid.resolved_credential.as_mut().unwrap().valid_until = Some("not-a-timestamp".to_string());
    assert!(CredentialInjector::create(&invalid).is_none());

    let mut expired = config(CredentialInjectionTarget::Bearer, Some("secret"));
    expired.resolved_credential.as_mut().unwrap().valid_until = Some("1970-01-01T00:00:01Z".to_string());
    assert!(CredentialInjector::create(&expired).is_none());
}

#[tokio::test]
async fn expired_runtime_generation_fails_before_request_mutation() {
    let plugin = CredentialInjector {
        name: "CredentialInjector",
        target: HeaderName::from_static("authorization"),
        value: Arc::new(HeaderValue::from_static("Bearer secret")),
        valid_until: Some(Instant::now() - std::time::Duration::from_secs(1)),
    };
    let mut session = crate::plugins::runtime::traits::session::MockPluginSession::new();
    let mut log = PluginLog::new("CredentialInjector");
    assert!(matches!(
        plugin.run_request(&mut session, &mut log).await,
        PluginRunningResult::ErrResponse {
            status: 500,
            body: None
        }
    ));
}

#[tokio::test]
async fn removes_client_value_then_defers_bearer() {
    let plugin = CredentialInjector::create(&config(CredentialInjectionTarget::Bearer, Some("secret"))).unwrap();
    let mut session = crate::plugins::runtime::traits::session::MockPluginSession::new();
    session
        .expect_is_remote_ip_header()
        .withf(|name| name == "authorization")
        .return_const(false);
    session.expect_request_header_map().return_const(HeaderMap::new());
    session
        .expect_remove_request_header()
        .withf(|name| name == "authorization")
        .returning(|_| Ok(()));
    session
        .expect_defer_credential_header()
        .withf(|name, value, valid_until| {
            name == "authorization"
                && value.as_bytes() == b"Bearer secret"
                && value.is_sensitive()
                && format!("{value:?}") == "Sensitive"
                && valid_until.is_none()
        })
        .returning(|_, _, _| Ok(()));

    let mut log = PluginLog::new("CredentialInjector");
    assert!(matches!(
        plugin.run_request(&mut session, &mut log).await,
        PluginRunningResult::GoodNext
    ));
    assert!(!format!("{log:?}").contains("secret"));
}

#[tokio::test]
async fn custom_header_uses_static_prefix() {
    let target = CredentialInjectionTarget::Header {
        name: "X-Provider-Token".to_string(),
        value_prefix: "Token ".to_string(),
    };
    let plugin = CredentialInjector::create(&config(target, Some("secret"))).unwrap();
    let mut session = crate::plugins::runtime::traits::session::MockPluginSession::new();
    session.expect_is_remote_ip_header().return_const(false);
    let mut headers = HeaderMap::new();
    headers.append(CONNECTION, HeaderValue::from_static("keep-alive, X-Other"));
    headers.append(CONNECTION, HeaderValue::from_static("Upgrade"));
    session.expect_request_header_map().return_const(headers);
    session.expect_remove_request_header().returning(|_| Ok(()));
    session
        .expect_defer_credential_header()
        .withf(|name, value, valid_until| {
            name == "x-provider-token"
                && value.as_bytes() == b"Token secret"
                && value.is_sensitive()
                && format!("{value:?}") == "Sensitive"
                && valid_until.is_none()
        })
        .returning(|_, _, _| Ok(()));

    let mut log = PluginLog::new("CredentialInjector");
    assert!(matches!(
        plugin.run_request(&mut session, &mut log).await,
        PluginRunningResult::GoodNext
    ));
}

#[tokio::test]
async fn rejects_dynamic_connection_and_remote_ip_targets() {
    let target = CredentialInjectionTarget::Header {
        name: "X-Provider-Token".to_string(),
        value_prefix: String::new(),
    };

    let plugin = CredentialInjector::create(&config(target, Some("secret"))).unwrap();
    let nominated = b"keep-alive, , x-PrOvIdEr-ToKeN, Upgrade".as_slice();
    let unrelated = b"X-Other".as_slice();
    let invalid = b"\xff".as_slice();
    for (first, second, reason) in [
        (unrelated, nominated, "err: credential target is connection-scoped"),
        (nominated, unrelated, "err: credential target is connection-scoped"),
        (nominated, invalid, "err: invalid Connection header"),
        (invalid, nominated, "err: invalid Connection header"),
        (unrelated, "é".as_bytes(), "err: invalid Connection header"),
    ] {
        let mut headers = HeaderMap::new();
        headers.append(CONNECTION, HeaderValue::from_bytes(first).unwrap());
        headers.append(CONNECTION, HeaderValue::from_bytes(second).unwrap());
        let mut session = crate::plugins::runtime::traits::session::MockPluginSession::new();
        session.expect_is_remote_ip_header().return_const(false);
        session.expect_request_header_map().return_const(headers);
        session.expect_remove_request_header().times(0);
        session.expect_defer_credential_header().times(0);
        let mut log = PluginLog::new("CredentialInjector");
        assert_eq!(
            plugin.run_request(&mut session, &mut log).await,
            PluginRunningResult::ErrResponse {
                status: 500,
                body: None
            }
        );
        assert_eq!(serde_json::to_value(&log).unwrap()["log"], serde_json::json!([reason]));
    }

    let mut session = crate::plugins::runtime::traits::session::MockPluginSession::new();
    session.expect_is_remote_ip_header().return_const(true);
    let mut log = PluginLog::new("CredentialInjector");
    assert!(matches!(
        plugin.run_request(&mut session, &mut log).await,
        PluginRunningResult::ErrResponse {
            status: 500,
            body: None
        }
    ));
}

#[test]
fn connection_target_check_borrows_repeated_fields_without_allocating() {
    let target = HeaderName::from_static("x-provider-token");
    let mut headers = HeaderMap::new();
    headers.append(CONNECTION, HeaderValue::from_static("keep-alive, X-Other"));
    for (line, expected) in [
        (HeaderValue::from_static("Upgrade"), Ok(())),
        (
            HeaderValue::from_static("X-Provider-Token"),
            Err("credential target is connection-scoped"),
        ),
        (
            HeaderValue::from_bytes(b"\xff").unwrap(),
            Err("invalid Connection header"),
        ),
    ] {
        headers.append(CONNECTION, line);
        let (result, calls) = crate::test_allocation_counter::count_allocations(|| {
            validate_connection_target(std::hint::black_box(&headers), &target)
        });
        assert_eq!(result, expected);
        assert_eq!(calls, 0);
    }
}
