use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn callout(origin: String, timeout_ms: u32) -> PendingCallout {
    PendingCallout {
        token: 7,
        origin,
        path: "/callout".to_string(),
        method: "GET".to_string(),
        authority: None,
        headers: Vec::new(),
        body: Vec::new(),
        timeout_ms,
    }
}

fn test_client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder().no_proxy().build().expect("test client")
}

#[test]
fn request_builder_rebuilds_body_framing_and_preserves_guest_headers() {
    let client = test_client();
    let callout = PendingCallout {
        token: 11,
        origin: "https://example.test:8443".to_string(),
        path: "/v1/check?tenant=blue".to_string(),
        method: "POST".to_string(),
        authority: Some("service.internal:9443".to_string()),
        headers: vec![
            ("content-length".to_string(), "999".to_string()),
            ("content-length".to_string(), "1".to_string()),
            ("transfer-encoding".to_string(), "chunked".to_string()),
            ("x-order".to_string(), "first".to_string()),
            ("bad header".to_string(), "skipped".to_string()),
            ("x-invalid".to_string(), "bad\nvalue".to_string()),
            ("x-order".to_string(), "second".to_string()),
        ],
        body: b"payload".to_vec(),
        timeout_ms: 500,
    };

    let (token, req) = build_callout_request(callout, &client).expect("callout request should build");

    assert_eq!(token, 11);
    assert_eq!(req.url().as_str(), "https://example.test:8443/v1/check?tenant=blue");
    assert_eq!(req.method(), reqwest::Method::POST);
    assert_eq!(
        req.body().and_then(reqwest::Body::as_bytes),
        Some(b"payload".as_slice())
    );
    assert_eq!(
        req.headers()
            .get(reqwest::header::HOST)
            .and_then(|value| value.to_str().ok()),
        Some("service.internal:9443")
    );
    assert_eq!(
        req.headers()
            .get_all(reqwest::header::CONTENT_LENGTH)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect::<Vec<_>>(),
        vec!["7"]
    );
    assert!(req.headers().get(reqwest::header::TRANSFER_ENCODING).is_none());
    assert_eq!(
        req.headers()
            .get_all("x-order")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect::<Vec<_>>(),
        vec!["first", "second"]
    );
    assert!(req.headers().get("bad header").is_none());
    assert!(req.headers().get("x-invalid").is_none());
}

#[test]
fn bodyless_request_removes_guest_framing_without_adding_zero_length() {
    let client = test_client();
    let mut callout = callout("https://example.test".to_string(), 500);
    callout.headers = vec![
        ("content-length".to_string(), "99".to_string()),
        ("transfer-encoding".to_string(), "chunked".to_string()),
    ];

    let (_, req) = build_callout_request(callout, &client).expect("bodyless callout request should build");

    assert!(req.body().is_none());
    assert!(req.headers().get(reqwest::header::CONTENT_LENGTH).is_none());
    assert!(req.headers().get(reqwest::header::TRANSFER_ENCODING).is_none());
}

#[tokio::test]
async fn unavailable_guarded_client_fails_without_network() {
    let server = wiremock::MockServer::start().await;
    let callout = callout(server.uri(), 1_000);
    let token = callout.token;

    let response = execute_callout_with_client(callout, 1_000, "test", Err(()), Instant::now(), None).await;

    assert_eq!(response.token, token);
    assert!(response.headers.is_empty());
    assert!(response.body.is_empty());
    assert!(
        server.received_requests().await.expect("read mock requests").is_empty(),
        "client initialization failure must not fall back to an unguarded request"
    );
}

#[tokio::test]
async fn sixty_five_callouts_can_reach_the_server_before_any_response() {
    const COUNT: usize = 65;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let serve = async {
        let mut streams = Vec::with_capacity(COUNT);
        for _ in 0..COUNT {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            streams.push(stream);
        }
        for mut stream in streams {
            stream.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
        }
    };
    let calls = (0..COUNT).map(|_| execute_callout(callout(origin.clone(), 10_000), 10_000, "test"));
    let (responses, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(futures::future::join_all(calls), serve)
    })
    .await
    .expect("all 65 requests should arrive before the first response");
    for response in responses {
        assert_eq!(response.headers.first().map(|h| h.1.as_str()), Some("204"));
    }
}

#[tokio::test]
async fn ready_body_polled_after_callout_deadline_is_a_failed_response() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let client = test_client();
    let started = Instant::now();
    let budget_ms = 250;
    let mut response = std::pin::pin!(execute_callout_with_client(
        callout(origin, budget_ms),
        u64::from(budget_ms),
        "test",
        Ok(&client),
        started,
        None,
    ));
    let serve = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n")
            .await
            .unwrap();
        stream
    };
    let mut stream = tokio::select! {
        stream = serve => stream,
        _ = &mut response => panic!("callout completed before response body"),
    };
    // Leave the callout unpolled, as while delivering a sibling callback.
    stream.write_all(b"x").await.unwrap();
    tokio::time::sleep_until(started + Duration::from_millis(u64::from(budget_ms))).await;
    let result = response.await;
    assert_eq!(result.token, 7);
    assert!(result.headers.is_empty() && result.body.is_empty());
}

#[tokio::test]
async fn body_stream_obeys_callout_deadline() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
    let addr = listener.local_addr().expect("test server address");
    let (headers_sent_tx, headers_sent_rx) = tokio::sync::oneshot::channel();
    let server_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept callout");
        let mut request = [0u8; 1024];
        let bytes_read = stream.read(&mut request).await.expect("read callout");
        assert!(bytes_read > 0, "callout request must not be empty");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n")
            .await
            .expect("write response headers");
        let _ = headers_sent_tx.send(());
        std::future::pending::<()>().await;
    });

    let callout = callout(format!("http://{addr}"), 500);
    let call_task = tokio::spawn(execute_callout(callout, 1_000, "test"));

    tokio::time::timeout(Duration::from_secs(2), headers_sent_rx)
        .await
        .expect("callout must receive response headers before its deadline")
        .expect("test server must report sent headers");
    let response = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("body stream must obey callout deadline")
        .expect("callout task must not panic");

    assert!(response.headers.is_empty());
    assert!(response.body.is_empty());
    server_task.abort();
}

#[tokio::test]
async fn fast_second_callout_resumes_and_abandons_slow_first_token() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::callout::tests",
        "fast_second_callout_resumes_and_abandons_slow_first_token",
        "EDGION_R0001_ISOLATED_TEST_CHILD",
        "fast_second_callout_resumes_and_abandons_slow_first_token",
        || async {
            use super::super::host_abi::WasmPhase;
            use super::super::vm_manager::{tests::actual_runtime, CalloutGrant, WasmVmManager};
            use edgion_resources::plugin_configs::WasmConfig;
            let guest = r#"(module
                (import "env" "proxy_continue_request" (func $resume (result i32)))
                (memory (export "memory") 1)
                (func (export "proxy_on_request_headers") (param i32 i32 i32) (result i32) i32.const 1)
                (func (export "proxy_on_http_call_response") (param i32 i32 i32 i32 i32)
                    local.get 1 i32.const 2 i32.ne if unreachable end
                    local.get 2 i32.eqz if unreachable end
                    call $resume drop))"#;
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), wat::parse_str(guest).unwrap()).unwrap();
            let mut config = WasmConfig::default();
            config.source.file = Some(file.path().to_string_lossy().into_owned());
            let manager = WasmVmManager::new_for_test();
            let runtime = actual_runtime(&manager, &config, CalloutGrant::none());
            let entry = runtime.get_or_load().await.unwrap();
            let mut lease = entry.acquire(100).unwrap();
            lease
                .state_mut()
                .begin_phase(WasmPhase::RequestHeaders, vec![], vec![], Default::default());
            lease.open_request(0, true).unwrap();
            let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fast = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            for (token, listener) in [(1, &slow), (2, &fast)] {
                let mut pending = callout(format!("http://{}", listener.local_addr().unwrap()), 10_000);
                pending.token = token;
                lease.state_mut().frame.pending_callouts.push(pending);
            }
            let serve = async {
                let (mut first, _) = slow.accept().await.unwrap();
                let mut request = [0; 1024];
                assert!(first.read(&mut request).await.unwrap() > 0);
                let (mut second, _) = fast.accept().await.unwrap();
                assert!(second.read(&mut request).await.unwrap() > 0);
                second.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
                first
            };
            let id = lease.context_id().unwrap();
            let (outcome, _held_open) = tokio::time::timeout(Duration::from_secs(10), async {
                tokio::join!(resolve_callouts_on(&mut lease, id, 10_000, "callout-test", None), serve)
            })
            .await
            .expect("the fast callback must resume while the first response is pending");
            let outcome = outcome.unwrap();
            assert_eq!((outcome.delivered, outcome.leftover), (1, 1));
            assert!(!lease.is_healthy());
            drop(lease);
            assert_eq!(entry.pool_len(), 0);
        },
    )
    .await;
}

/// wasm-03: reqwest appends guest headers through the panicking
/// `HeaderMap::append`, which fails past 24,576 distinct names. The builder
/// must fail the callout instead of reaching that limit.
#[test]
fn request_builder_rejects_header_pairs_over_cap_without_panicking() {
    let client = test_client();
    let distinct = |count: usize| {
        (0..count)
            .map(|index| (format!("x-h{index}"), String::new()))
            .collect::<Vec<_>>()
    };

    let mut over_limit = callout("https://example.test".to_string(), 500);
    over_limit.headers = distinct(25_000);
    assert!(build_callout_request(over_limit, &client).is_err());

    let mut over_cap = callout("https://example.test".to_string(), 500);
    over_cap.headers = distinct(MAX_CALLOUT_REQUEST_HEADER_PAIRS + 1);
    assert!(build_callout_request(over_cap, &client).is_err());

    let mut at_cap = callout("https://example.test".to_string(), 500);
    at_cap.headers = distinct(MAX_CALLOUT_REQUEST_HEADER_PAIRS);
    let (_, req) = build_callout_request(at_cap, &client).expect("callout at the header cap should build");
    assert_eq!(req.headers().len(), MAX_CALLOUT_REQUEST_HEADER_PAIRS);
}

#[test]
fn response_header_snapshot_rejects_bytes_and_count_before_copying() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x",
        reqwest::header::HeaderValue::from_bytes(&vec![b'a'; 65535]).unwrap(),
    );
    assert!(validate_response_headers(&headers).is_ok());
    headers.append("x", reqwest::header::HeaderValue::from_static("a"));
    assert!(validate_response_headers(&headers).is_err());
    headers.clear();
    for _ in 0..1024 {
        headers.append("x", reqwest::header::HeaderValue::from_static(""));
    }
    assert!(validate_response_headers(&headers).is_ok());
    headers.append("x", reqwest::header::HeaderValue::from_static(""));
    assert!(validate_response_headers(&headers).is_err());
}

#[tokio::test]
async fn expired_request_abandons_tokens_without_guest_callback() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::callout::tests",
        "expired_request_abandons_tokens_without_guest_callback",
        "EDGION_R0001_ISOLATED_TEST_CHILD",
        "expired_request_abandons_tokens_without_guest_callback",
        || async {
            use super::super::vm_manager::{tests::actual_runtime, CalloutGrant, WasmVmManager};
            let guest = r#"(module (memory (export "memory") 1)
                (func (export "proxy_on_request_headers") (param i32 i32 i32) (result i32) i32.const 1)
                (func (export "proxy_on_http_call_response") (param i32 i32 i32 i32 i32) unreachable))"#;
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), wat::parse_str(guest).unwrap()).unwrap();
            let mut config = edgion_resources::plugin_configs::WasmConfig::default();
            config.source.file = Some(file.path().to_string_lossy().into_owned());
            let manager = WasmVmManager::new_for_test();
            let runtime = actual_runtime(&manager, &config, CalloutGrant::none());
            let entry = runtime.get_or_load().await.unwrap();
            let mut lease = entry.acquire(100).unwrap();
            lease.open_request(0, true).unwrap();
            lease
                .state_mut()
                .frame
                .pending_callouts
                .push(callout("https://example.test".into(), 1000));
            let id = lease.context_id().unwrap();
            let error = resolve_callouts_on(&mut lease, id, 1000, "expired", Some(tokio::time::Instant::now()))
                .await
                .err()
                .unwrap();
            assert_eq!(error, "wasm request deadline expired");
            assert!(!lease.is_healthy());
            drop(lease);
            assert_eq!(entry.pool_len(), 0);
        },
    )
    .await;
}

#[test]
fn callout_request_checks_configured_cidr_for_literal_origin() {
    use crate::test_blocked_cidr::{install, BLOCKED_CIDR_TEST_IP};
    install();
    let client = test_client();
    let blocked = format!("http://[::ffff:{BLOCKED_CIDR_TEST_IP}]");
    assert!(build_callout_request(callout(blocked, 500), &client).is_err());
    assert!(build_callout_request(callout("http://224.0.0.1".into(), 500), &client).is_err());
    assert!(build_callout_request(callout("http://127.0.0.1".into(), 500), &client).is_ok());
}
