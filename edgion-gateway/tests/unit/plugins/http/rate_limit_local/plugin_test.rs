use super::*;
use crate::plugins::runtime::traits::session::MockPluginSession;
use edgion_resources::resources::edgion_plugins::OnKeyMiss;
use parking_lot::Mutex;
use std::sync::Arc;

use crate::plugins::runtime::PingoraSessionAdapter;
use crate::EdgionHttpContext;
use edgion_resources::resources::edgion_plugins::plugin_configs::LimitHeaderNames;
use pingora_proxy::Session;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn quota_names(prefix: &str) -> LimitHeaderNames {
    LimitHeaderNames {
        limit: Some(format!("{prefix}-Limit")),
        remaining: Some(format!("{prefix}-Remaining")),
        reset: Some(format!("{prefix}-Reset")),
        retry_in: Some(format!("{prefix}-Wait")),
    }
}

#[tokio::test]
async fn rejecting_limiter_owns_matching_http_headers() {
    for (first, second) in [
        (None, None),
        (Some("X-Budget"), Some("x-budget")),
        (Some("X-Outer"), Some("X-Inner")),
    ] {
        let limiter = |rate, interval: &str, names: Option<&str>| {
            let mut config = RateLimitLocalConfig {
                rate,
                interval: interval.into(),
                default_key: Some("shared".into()),
                header_names: names.map(quota_names),
                ..Default::default()
            };
            config.validate().unwrap();
            RateLimitLocal::create(&config)
        };
        let outer = limiter(100, "60s", first);
        let inner = limiter(1, "10s", second);
        let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        for rejected in [false, true] {
            let (mut client, server) = tokio::io::duplex(8192);
            client
                .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
                .await
                .unwrap();
            let mut session = Session::new_h1(Box::new(server));
            session.read_request().await.unwrap();
            let mut ctx = EdgionHttpContext::default();
            let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
            adapter.set_response_header("X-Unrelated", "kept").unwrap();
            let mut log = PluginLog::new("RateLimitLocal");
            let before = now();
            assert_eq!(
                outer.run_request(&mut adapter, &mut log).await,
                PluginRunningResult::GoodNext
            );
            let result = inner.run_request(&mut adapter, &mut log).await;
            if rejected {
                assert_eq!(result, PluginRunningResult::ErrTerminateRequest);
            } else {
                assert_eq!(result, PluginRunningResult::GoodNext);
                let mut response = ResponseHeader::build(200, None).unwrap();
                ctx.apply_pending_response_header_ops(&mut response);
                session.write_response_header(Box::new(response), true).await.unwrap();
            }
            drop(session);
            let mut wire = String::new();
            client.read_to_string(&mut wire).await.unwrap();
            let (head, _) = wire.split_once("\r\n\r\n").unwrap();
            assert!(
                head.starts_with(if rejected { "HTTP/1.1 429 " } else { "HTTP/1.1 200 " }),
                "{head}"
            );
            let field = |name: &str| {
                let mut values = head
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .filter(|(key, _)| key.eq_ignore_ascii_case(name));
                let value = values
                    .next()
                    .unwrap_or_else(|| panic!("missing {name} in {head}"))
                    .1
                    .trim();
                assert!(values.next().is_none(), "duplicate {name}");
                value
            };
            let prefix = second.unwrap_or("X-RateLimit");
            assert_eq!(field("X-Unrelated"), "kept");
            assert_eq!(field(&format!("{prefix}-Limit")), "1");
            assert_eq!(field(&format!("{prefix}-Remaining")), "0");
            let reset = field(&format!("{prefix}-Reset")).parse::<u64>().unwrap();
            assert!((before + 10..=now() + 10).contains(&reset));
            if rejected {
                assert_eq!(field("Retry-After"), "10");
            }
            if second.is_some() {
                assert_eq!(field(&format!("{prefix}-Wait")), "10.0s");
            }
            if first == Some("X-Outer") {
                assert_eq!(field("X-Outer-Limit"), "100");
                assert_eq!(field("X-Outer-Remaining"), if rejected { "98" } else { "99" });
            }
        }
    }
}

#[tokio::test]
async fn retry_after_and_custom_retry_in_are_distinct_on_http_rejection() {
    let mut config = RateLimitLocalConfig {
        rate: 1,
        interval: "500ms".into(),
        key: vec![edgion_resources::common::KeyGet::Header { name: "X-Key".into() }],
        on_key_miss: OnKeyMiss::Deny,
        header_names: Some(LimitHeaderNames {
            retry_in: Some("X-Retry-In".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    config.validate().unwrap();
    let limiter = RateLimitLocal::create(&config);
    for (key, allowed) in [("X-Key: shared\r\n", true), ("X-Key: shared\r\n", false), ("", false)] {
        let (mut client, server) = tokio::io::duplex(8192);
        let request = format!("GET / HTTP/1.1\r\nHost: example.com\r\n{key}\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        let mut session = Session::new_h1(Box::new(server));
        session.read_request().await.unwrap();
        let mut ctx = EdgionHttpContext::default();
        let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
        let result = limiter
            .run_request(&mut adapter, &mut PluginLog::new("RateLimitLocal"))
            .await;
        if allowed {
            assert_eq!(result, PluginRunningResult::GoodNext);
            continue;
        }
        assert_eq!(result, PluginRunningResult::ErrTerminateRequest);
        drop(session);
        let mut wire = String::new();
        client.read_to_string(&mut wire).await.unwrap();
        let (head, _) = wire.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 429 "), "{head}");
        let values = |name: &str| {
            head.lines()
                .filter_map(|line| line.split_once(':'))
                .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.trim())
                .collect::<Vec<_>>()
        };
        if key.is_empty() {
            assert!(values("Retry-After").is_empty());
            assert_eq!(values("X-Retry-In"), ["0ms"]);
        } else {
            assert_eq!(values("Retry-After"), ["1"]);
            assert_eq!(values("X-Retry-In"), ["500ms"]);
        }
    }
}

fn create_basic_config() -> RateLimitLocalConfig {
    let mut config = RateLimitLocalConfig {
        rate: 5,
        interval: "1s".to_string(),
        reject_message: Some("Too many requests".to_string()),
        ..Default::default()
    };
    let _ = config.validate();
    config
}

#[test]
fn plugin_name_is_shared_static_storage() {
    let config = create_basic_config();
    let plugin1 = RateLimitLocal::create(&config);
    let plugin2 = RateLimitLocal::create(&config);

    assert_eq!(plugin1.name(), "RateLimitLocal");
    assert!(std::ptr::eq(plugin1.name(), plugin2.name()));
}

#[tokio::test]
async fn reject_body_matches_previous_json_encoding_without_mutating_caller_config() {
    let message = "Too \"many\"\nrequests";
    let config = RateLimitLocalConfig {
        reject_message: Some(message.to_string()),
        on_key_miss: OnKeyMiss::Deny,
        header_names: Some(LimitHeaderNames {
            retry_in: Some("X-Wait".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let caller_snapshot = serde_json::to_value(&config).expect("config should serialize");
    let expected = Bytes::from(serde_json::json!({"message": message}).to_string());
    let plugin = RateLimitLocal::create(&config);

    assert_eq!(serde_json::to_value(&config).unwrap(), caller_snapshot);

    let captured_body = Arc::new(Mutex::new(None));
    let captured_body_for_mock = Arc::clone(&captured_body);
    let mut session = MockPluginSession::new();
    session.expect_key_get().return_const(None::<String>);
    session.expect_is_grpc_request().return_const(false);
    session.expect_set_response_header().times(1).returning(|name, value| {
        assert_eq!(name, "X-Wait");
        assert_eq!(value, "0ms");
        Ok(())
    });
    session
        .expect_write_response_header()
        .times(1)
        .returning(|response, end| {
            assert!(!response.headers.contains_key("retry-after"));
            assert!(!end);
            Ok(())
        });
    session
        .expect_write_response_body()
        .times(1)
        .returning(move |body, end| {
            assert!(end);
            *captured_body_for_mock.lock() = body;
            Ok(())
        });

    let mut plugin_log = PluginLog::new("RateLimitLocal");
    assert_eq!(
        plugin.run_request(&mut session, &mut plugin_log).await,
        PluginRunningResult::ErrTerminateRequest
    );
    assert_eq!(captured_body.lock().as_ref(), Some(&expected));
}

#[tokio::test]
async fn repeated_missing_key_denials_clone_the_precomputed_body() {
    let config = RateLimitLocalConfig {
        on_key_miss: OnKeyMiss::Deny,
        ..Default::default()
    };
    let plugin = RateLimitLocal::create(&config);
    let captured_bodies = Arc::new(Mutex::new(Vec::new()));
    let captured_bodies_for_mock = Arc::clone(&captured_bodies);
    let mut session = MockPluginSession::new();
    session.expect_key_get().times(2).return_const(None::<String>);
    session.expect_is_grpc_request().return_const(true);
    session
        .expect_write_response_header()
        .times(2)
        .returning(|response, end| {
            // gRPC replaces this HTTP response. Its queue must not gain these fields.
            assert_eq!(response.headers["X-RateLimit-Remaining"], "0");
            assert!(!end);
            Ok(())
        });
    session
        .expect_write_response_body()
        .times(2)
        .returning(move |body, end| {
            assert!(end);
            captured_bodies_for_mock
                .lock()
                .push(body.expect("rejection must have a body"));
            Ok(())
        });

    for _ in 0..2 {
        let mut plugin_log = PluginLog::new("RateLimitLocal");
        assert_eq!(
            plugin.run_request(&mut session, &mut plugin_log).await,
            PluginRunningResult::ErrTerminateRequest
        );
    }

    let bodies = captured_bodies.lock();
    assert_eq!(bodies.len(), 2);
    assert!(!bodies[0].is_empty());
    assert_eq!(bodies[0], bodies[1]);
    assert!(std::ptr::eq(bodies[0].as_ptr(), bodies[1].as_ptr()));
}

#[tokio::test]
async fn test_separate_plugin_instances() {
    // Test that different plugin instances have separate rate limiting state
    let config = create_basic_config();
    let plugin1 = RateLimitLocal::create(&config);
    let plugin2 = RateLimitLocal::create(&config);

    let shared_ip = "shared_ip_test";

    // Exhaust plugin1's limit
    for _ in 0..5 {
        let mut mock_session = MockPluginSession::new();
        let mut plugin_log = PluginLog::new("RateLimitLocal");
        mock_session.expect_key_get().return_const(Some(shared_ip.to_string()));
        mock_session.expect_set_response_header().returning(|_, _| Ok(()));
        plugin1.run_request(&mut mock_session, &mut plugin_log).await;
    }

    // plugin2 should still allow (separate Rate instance)
    let mut mock_session = MockPluginSession::new();
    let mut plugin_log = PluginLog::new("RateLimitLocal");
    mock_session.expect_key_get().return_const(Some(shared_ip.to_string()));
    mock_session.expect_set_response_header().returning(|_, _| Ok(()));

    let result = plugin2.run_request(&mut mock_session, &mut plugin_log).await;
    assert_eq!(result, PluginRunningResult::GoodNext);
    assert!(plugin_log.contains("Allow kl="));
}
