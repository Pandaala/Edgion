use super::*;
use crate::observe::RequestDiagnostic;
use async_trait::async_trait;
use bytes::Bytes;
use edgion_resources::resources::edgion_plugins::DslConfig;
use edgion_resources::resources::{EdgionPlugin, KeyAuthConfig, RequestFilterEntry};
use edgion_resources::EdgionErrorCode;
use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;

fn compile_scoped_request_entries(
    entries: Vec<RequestFilterEntry>,
    deny: serde_json::Value,
) -> Arc<crate::plugins::http::CompiledPlugins> {
    use crate::plugins::http::plugin_generation::PluginGeneration;
    use edgion_resources::resources::edgion_plugins::{EdgionPlugins, EdgionPluginsSpec};
    use edgion_resources::resources::plugin_policy::PluginPolicyConfig;
    let policy: PluginPolicyConfig = serde_json::from_value(serde_json::json!({"deny": deny})).unwrap();
    let mut generation = PluginGeneration::new(EdgionPlugins::new(
        "scoped-test",
        EdgionPluginsSpec {
            current_status: None,
            request_plugins: Some(entries),
            ..Default::default()
        },
    ));
    generation.set_class_policy("test", Some(&policy.compile().unwrap()));
    generation.compile_for_class("test", &[])
}

async fn session_from_request(raw_request: &[u8]) -> Session {
    let (mut client, server) = tokio::io::duplex(4096);
    let stream: pingora_core::protocols::Stream = Box::new(server);
    let mut session = Session::new_h1(stream);
    client.write_all(raw_request).await.unwrap();
    drop(client);
    assert!(session.read_request().await.unwrap());
    session
}

#[test]
fn elapsed_micros_saturates_a_future_start_to_zero() {
    let started = Instant::now()
        .checked_add(Duration::from_secs(60))
        .expect("adding one minute to the current instant must remain representable");

    assert_eq!(elapsed_micros(started), 0);
}

struct FixedResultFilter(PluginRunningResult);

struct GraphqlLocalErrorFilter;

struct QueuedPlainHeaderFilter;

#[async_trait]
impl RequestFilter for QueuedPlainHeaderFilter {
    fn name(&self) -> &str {
        "QueuedPlainHeader"
    }
    async fn run_request(&self, session: &mut dyn PluginSession, _plugin_log: &mut PluginLog) -> PluginRunningResult {
        session.set_response_header("Content-Type", "text/plain").unwrap();
        PluginRunningResult::GoodNext
    }
}

#[async_trait]
impl RequestFilter for GraphqlLocalErrorFilter {
    fn name(&self) -> &str {
        "GraphqlLocalError"
    }

    async fn run_request(&self, session: &mut dyn PluginSession, _plugin_log: &mut PluginLog) -> PluginRunningResult {
        assert!(session.set_response_header("Content-Length", "999").is_err());
        assert!(session.set_response_header("Transfer-Encoding", "chunked").is_err());
        crate::plugins::http::common::graphql_request::reject(session, 400)
    }
}

#[async_trait]
impl RequestFilter for FixedResultFilter {
    fn name(&self) -> &str {
        "FixedResult"
    }

    async fn run_request(&self, _session: &mut dyn PluginSession, _plugin_log: &mut PluginLog) -> PluginRunningResult {
        self.0.clone()
    }
}

struct SelfWritingFilter {
    client: Mutex<Option<tokio::io::DuplexStream>>,
}

#[async_trait]
impl RequestFilter for SelfWritingFilter {
    fn name(&self) -> &str {
        "SelfWriting"
    }

    async fn run_request(&self, session: &mut dyn PluginSession, _plugin_log: &mut PluginLog) -> PluginRunningResult {
        let mut response = ResponseHeader::build(401, None).unwrap();
        response.insert_header("content-length", "6").unwrap();
        session
            .write_response_header(Box::new(response), false)
            .await
            .expect("header should be delivered before the test closes the client");
        drop(self.client.lock().take());
        let _ = session
            .write_response_body(Some(bytes::Bytes::from_static(b"denied")), true)
            .await;
        PluginRunningResult::ErrTerminateRequest
    }
}

async fn plugin_test_session() -> (Session, tokio::io::DuplexStream) {
    let (mut client, server) = tokio::io::duplex(4096);
    let stream: pingora_core::protocols::Stream = Box::new(server);
    let mut session = Session::new_h1(stream);
    client
        .write_all(b"GET /plugin-test HTTP/1.1\r\nHost: test\r\n\r\n")
        .await
        .unwrap();
    session.read_request().await.unwrap();
    (session, client)
}

fn client_closed_count(ctx: &EdgionHttpContext) -> usize {
    ctx.diagnostics
        .entries()
        .iter()
        .filter(|entry| **entry == RequestDiagnostic::Error(EdgionErrorCode::ClientClosed))
        .count()
}

fn terminate_dsl_config(bytecode: bool) -> DslConfig {
    use edgion_dsl::validator::{compile_dsl_source, ValidationLimits};
    let source = r#"
            resp.set_header("x-terminate", "selected")
            return terminate()
        "#;
    DslConfig {
        name: "terminate-contract".to_string(),
        source: (!bytecode).then(|| source.to_string()),
        bytecode: bytecode.then(|| compile_dsl_source(source, &ValidationLimits::default()).unwrap()),
        // The default Ignore policy must not turn an explicit rejection into a pass.
        ..Default::default()
    }
}

fn after_terminate_dsl_config() -> DslConfig {
    DslConfig {
        name: "after-terminate".to_string(),
        source: Some(r#"resp.set_header("x-after-terminate", "unexpected")"#.to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn dsl_terminate_request_writes_empty_502_without_fallback() {
    use crate::runtime::server::{terminate_with_fallback, ServerHeaderOpts};
    use crate::PendingHeaderOp;
    for bytecode in [false, true] {
        for method in [http::Method::GET, http::Method::HEAD] {
            let (mut session, mut client) = plugin_test_session().await;
            session.req_header_mut().set_method(method);
            let mut ctx = EdgionHttpContext::default();
            for (name, value) in [("content-length", "999"), ("transfer-encoding", "chunked")] {
                ctx.queue_pending_response_header_op(PendingHeaderOp::Set {
                    name: name.to_string(),
                    value: http::HeaderValue::from_static(value),
                });
            }
            let mut runtime = PluginRuntime::new();
            runtime.add_request_filter(DslPlugin::from_config(&terminate_dsl_config(bytecode)).unwrap());
            runtime.add_request_filter(DslPlugin::from_config(&after_terminate_dsl_config()).unwrap());
            runtime.run_request_plugins(&mut session, &mut ctx).await;
            assert!(ctx.plugin_terminated());
            assert_eq!(ctx.final_downstream_status(), Some(502));
            // The proxy invokes this after a stopped request chain. A legitimate
            // local response already owns the reply, so this must be a no-op.
            terminate_with_fallback(&mut session, &mut ctx, &ServerHeaderOpts::default())
                .await
                .unwrap();
            assert!(!ctx
                .diagnostics
                .contains_error(EdgionErrorCode::PluginTerminateWithoutResponse));
            let stages = ctx.stage_logs();
            assert_eq!(stages.len(), 1);
            assert_eq!(stages[0].filters.len(), 1);
            assert_eq!(stages[0].filters[0].render_for_test(), "Deny 502");
            drop(session);
            let raw = String::from_utf8(read_client_response(&mut client).await).unwrap();
            let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
            let headers = headers.to_ascii_lowercase();
            assert!(headers.starts_with("http/1.1 502"), "{raw}");
            assert!(headers.contains("content-length: 0"), "{raw}");
            assert!(!headers.contains("transfer-encoding"), "{raw}");
            assert!(headers.contains("content-type: text/plain"), "{raw}");
            assert!(headers.contains("x-terminate: selected"), "{raw}");
            assert!(!headers.contains("x-after-terminate"), "{raw}");
            assert!(body.is_empty(), "{raw}");
        }
    }
}

/// The in-memory H1 session exercises the gRPC writer's status mapping;
/// actual H2 trailer interoperability is tracked by the E2E follow-up.
#[tokio::test]
async fn dsl_terminate_request_maps_grpc_without_fallback() {
    for bytecode in [false, true] {
        for route_only in [false, true] {
            let (mut session, mut client) = plugin_test_session().await;
            let mut ctx = EdgionHttpContext::default();
            ctx.request_info.is_grpc_request = !route_only;
            ctx.is_grpc_route_matched = route_only;
            let mut runtime = PluginRuntime::new();
            runtime.add_request_filter(DslPlugin::from_config(&terminate_dsl_config(bytecode)).unwrap());
            runtime.add_request_filter(DslPlugin::from_config(&after_terminate_dsl_config()).unwrap());
            runtime.run_request_plugins(&mut session, &mut ctx).await;
            assert!(ctx.plugin_terminated());
            assert_eq!(ctx.final_downstream_status(), Some(200));
            assert_eq!(ctx.request_info.grpc_status(), Some(13));
            assert!(!ctx
                .diagnostics
                .contains_error(EdgionErrorCode::PluginTerminateWithoutResponse));
            assert_eq!(ctx.stage_logs()[0].filters.len(), 1);
            drop(session);
            let raw = String::from_utf8(read_client_response(&mut client).await).unwrap();
            let raw = raw.to_ascii_lowercase();
            assert!(raw.starts_with("http/1.1 200"), "{raw}");
            assert!(raw.contains("grpc-status: 13"), "{raw}");
            assert!(raw.contains("grpc-message: internal"), "{raw}");
            assert!(raw.contains("x-terminate: selected"), "{raw}");
            assert!(!raw.contains("x-after-terminate"), "{raw}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dsl_terminate_response_stages_empty_local_reply() {
    use crate::PendingHeaderOp;
    for bytecode in [false, true] {
        for (method, upstream_status) in [
            (http::Method::GET, 200),
            (http::Method::HEAD, 200),
            (http::Method::GET, 204),
            (http::Method::CONNECT, 403),
        ] {
            let (mut session, _client) = plugin_test_session().await;
            session.req_header_mut().set_method(method.clone());
            // A request-side upgrade intent alone must not prevent replacement.
            session.req_header_mut().insert_header("upgrade", "websocket").unwrap();
            let mut ctx = EdgionHttpContext::default();
            ctx.queue_pending_response_header_op(PendingHeaderOp::Set {
                name: "x-queued".to_string(),
                value: http::HeaderValue::from_static("retained"),
            });
            if method != http::Method::HEAD {
                for (name, value) in [("content-length", "999"), ("transfer-encoding", "chunked")] {
                    ctx.queue_pending_response_header_op(PendingHeaderOp::Set {
                        name: name.to_string(),
                        value: http::HeaderValue::from_static(value),
                    });
                }
            }
            let mut upstream = ResponseHeader::build(upstream_status, None).unwrap();
            upstream.insert_header("x-upstream-private", "discard").unwrap();
            let mut runtime = PluginRuntime::new();
            runtime.add_upstream_response(DslPlugin::from_config_response(&terminate_dsl_config(bytecode)).unwrap());
            runtime.add_upstream_response(DslPlugin::from_config_response(&after_terminate_dsl_config()).unwrap());
            runtime
                .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut upstream)
                .await;
            assert!(ctx.plugin_terminated());
            assert_eq!(ctx.response_denial(), None);
            assert!(!ctx
                .diagnostics
                .contains_error(EdgionErrorCode::PluginTerminateWithoutResponse));
            assert_eq!(ctx.stage_logs()[0].filters.len(), 1);
            let log = ctx.stage_logs()[0].filters[0].render_for_test();
            assert_eq!(log.matches("Deny 502").count(), 1);
            assert!(log.contains("replace response 502"));
            let (reply, body) = ctx.take_pending_response_local_reply().expect("local reply staged");
            assert_eq!(reply.status.as_u16(), 502);
            assert!(body.is_empty());
            // Response-phase resp.set_header edits the bound upstream header.
            // Only queued request-phase operations survive local replacement.
            assert_eq!(upstream.headers["x-terminate"], "selected");
            assert!(!upstream.headers.contains_key("x-after-terminate"));
            assert!(!reply.headers.contains_key("x-terminate"));
            assert_eq!(reply.headers["x-queued"], "retained");
            assert!(!reply.headers.contains_key("x-upstream-private"));
            assert!(!reply.headers.contains_key("x-after-terminate"));
            if method != http::Method::HEAD {
                assert_eq!(reply.headers["content-length"], "0");
                assert!(!reply.headers.contains_key("transfer-encoding"));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dsl_terminate_response_refusal_arms_denial_without_plugin_bug() {
    use crate::ResponseStageDenial;
    for (method, upstream_status, grpc_request, grpc_route) in [
        (http::Method::GET, 101, false, false),
        (http::Method::CONNECT, 200, false, false),
        (http::Method::POST, 200, true, false),
        (http::Method::POST, 200, false, true),
    ] {
        let (mut session, _client) = plugin_test_session().await;
        session.req_header_mut().set_method(method);
        let mut ctx = EdgionHttpContext::default();
        ctx.request_info.is_grpc_request = grpc_request;
        ctx.is_grpc_route_matched = grpc_route;
        let mut upstream = ResponseHeader::build(upstream_status, None).unwrap();
        let mut runtime = PluginRuntime::new();
        runtime.add_upstream_response(DslPlugin::from_config_response(&terminate_dsl_config(false)).unwrap());
        runtime.add_upstream_response(DslPlugin::from_config_response(&after_terminate_dsl_config()).unwrap());
        runtime
            .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut upstream)
            .await;
        assert!(ctx.plugin_terminated());
        assert!(ctx.take_pending_response_local_reply().is_none());
        assert_eq!(ctx.response_denial(), Some(&ResponseStageDenial::Http(502)));
        assert!(!ctx
            .diagnostics
            .contains_error(EdgionErrorCode::PluginTerminateWithoutResponse));
        assert!(ctx
            .diagnostics
            .contains_error(EdgionErrorCode::PluginResponseDenyAborted));
        assert_eq!(
            ctx.diagnostics
                .contains_error(EdgionErrorCode::PluginResponseReplaceUnsupportedGrpc),
            grpc_request || grpc_route
        );
        assert_eq!(ctx.stage_logs()[0].filters.len(), 1);
    }
}

#[tokio::test]
async fn err_response_writer_failures_record_client_closed_once() {
    let (mut session, client) = plugin_test_session().await;
    drop(client);
    let mut ctx = EdgionHttpContext::default();
    let mut runtime = PluginRuntime::new();
    runtime.add_request_filter(Box::new(FixedResultFilter(PluginRunningResult::ErrResponse {
        status: 403,
        body: Some(Bytes::from_static(b"denied")),
    })));

    runtime.run_request_plugins(&mut session, &mut ctx).await;

    assert_eq!(ctx.final_downstream_status(), Some(403));
    assert_eq!(client_closed_count(&ctx), 1);
}

#[tokio::test]
async fn graphql_local_error_uses_http_json_framing_and_preserves_native_grpc_owner() {
    for grpc in [false, true] {
        let (mut session, mut client) = plugin_test_session().await;
        let mut ctx = EdgionHttpContext::default();
        ctx.request_info.is_grpc_request = grpc;
        let mut runtime = PluginRuntime::new();
        runtime.add_request_filter(Box::new(GraphqlLocalErrorFilter));
        runtime.run_request_plugins(&mut session, &mut ctx).await;
        let bytes = read_client_response(&mut client).await;
        let raw = String::from_utf8(bytes).unwrap();
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
        let headers = headers.to_ascii_lowercase();
        assert!(!headers.contains("content-length: 999"));
        assert!(!headers.contains("transfer-encoding:"));
        if grpc {
            assert!(headers.starts_with("http/1.1 200"));
            assert!(headers.contains("content-type: application/grpc"));
            assert!(!headers.contains("content-type: application/json"));
            assert!(headers.contains("grpc-status:"));
            assert!(body.is_empty());
        } else {
            assert!(headers.starts_with("http/1.1 400"));
            assert!(headers.contains("content-type: application/json"));
            assert!(headers.contains(&format!("content-length: {}", body.len())));
            assert_eq!(
                body.as_bytes(),
                crate::plugins::http::common::graphql_request::error_body(400).as_ref()
            );
        }
    }
}

#[tokio::test]
async fn graphql_limiter_json_rejection_overrides_earlier_queued_type_without_changing_ordinary_limiter() {
    use crate::plugins::http::common::graphql_request;
    use crate::plugins::http::rate_limit_redis::RateLimitRedis;
    use edgion_resources::plugin_configs::RateLimitRedisConfig;
    let config: RateLimitRedisConfig = serde_json::from_value(serde_json::json!({"quotas":[{"name":"default",
        "key":[{"type":"header","name":"x-missing-identity"}],
        "policies":[{"rate":100,"interval":"1s"}],
        "onKeyMiss":"Deny"
    ,}],
        "redisRef":"default/unused-graphql-header-test",}))
    .unwrap();
    for graphql in [false, true] {
        let (mut session, mut client) = plugin_test_session().await;
        let mut ctx = EdgionHttpContext::default();
        let mut runtime = PluginRuntime::new();
        runtime.add_request_filter(Box::new(QueuedPlainHeaderFilter));
        let limiter = RateLimitRedis::new(&config, "default/header-test/#0");
        let limiter = if graphql {
            limiter.with_json_rejection_body(graphql_request::error_body(429))
        } else {
            limiter
        };
        runtime.add_request_filter(Box::new(limiter));
        runtime.run_request_plugins(&mut session, &mut ctx).await;
        let raw = String::from_utf8(read_client_response(&mut client).await).unwrap();
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
        let headers = headers.to_ascii_lowercase();
        assert!(headers.starts_with("http/1.1 429"));
        assert!(!headers.contains("retry-after:"));
        if graphql {
            assert!(headers.contains("content-type: application/json"));
            assert!(body.contains(std::str::from_utf8(&graphql_request::error_body(429)).unwrap()));
        } else {
            assert!(headers.contains("content-type: text/plain"));
            assert!(body.contains("Rate limit exceeded"));
        }
    }
}

#[tokio::test]
async fn invalid_request_plugin_reply_uses_a_final_500() {
    let (mut session, mut client) = plugin_test_session().await;
    let mut ctx = EdgionHttpContext::default();
    let mut runtime = PluginRuntime::new();
    runtime.add_request_filter(Box::new(FixedResultFilter(PluginRunningResult::ErrResponse {
        status: 100,
        body: None,
    })));

    runtime.run_request_plugins(&mut session, &mut ctx).await;

    assert_eq!(ctx.final_downstream_status(), Some(500));
    assert!(String::from_utf8_lossy(&read_client_response(&mut client).await).starts_with("HTTP/1.1 500"));
}

#[tokio::test]
async fn failed_request_reply_claim_does_not_write_a_body() {
    let (mut session, _client) = plugin_test_session().await;
    let mut ctx = EdgionHttpContext::default();
    assert!(ctx.claim_final_response(204));
    let mut runtime = PluginRuntime::new();
    runtime.add_request_filter(Box::new(FixedResultFilter(PluginRunningResult::ErrResponse {
        status: 403,
        body: Some(Bytes::from_static(b"denied")),
    })));

    runtime.run_request_plugins(&mut session, &mut ctx).await;

    assert!(session.response_written().is_none());
    assert_eq!(ctx.final_downstream_status(), Some(204));
}

/// Read whatever the gateway wrote to the duplex client end. The gRPC
/// trailers-only reply is a single HTTP/1 header block, so the raw bytes
/// are enough to assert what reached the wire.
async fn read_client_response(client: &mut tokio::io::DuplexStream) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
        .await
        .expect("gateway wrote a response")
        .expect("read succeeds");
    buf.truncate(n);
    buf
}

/// A UTF-8 `ErrResponse` body on a gRPC route is carried verbatim as
/// `grpc-message`, exactly as before the body became raw `Bytes`.
#[tokio::test]
async fn err_response_on_grpc_route_carries_utf8_body_as_message() {
    let (mut session, mut client) = plugin_test_session().await;
    let mut ctx = EdgionHttpContext::default();
    ctx.request_info.is_grpc_request = true;
    let mut runtime = PluginRuntime::new();
    runtime.add_request_filter(Box::new(FixedResultFilter(PluginRunningResult::ErrResponse {
        status: 403,
        body: Some(Bytes::from_static(b"tenant quota exhausted")),
    })));

    runtime.run_request_plugins(&mut session, &mut ctx).await;
    let raw = String::from_utf8_lossy(&read_client_response(&mut client).await).into_owned();

    assert_eq!(ctx.request_info.grpc_status(), Some(http_to_grpc_status(403).0));
    assert!(
        raw.contains("grpc-message: tenant quota exhausted"),
        "plugin body must reach grpc-message verbatim; got: {raw}"
    );
    assert!(
        !ctx.diagnostics
            .entries()
            .contains(&RequestDiagnostic::Error(EdgionErrorCode::PluginGrpcMessageBodyNotUtf8)),
        "a valid UTF-8 body must not raise the not-utf8 marker"
    );
}

/// A non-UTF-8 body cannot be a `grpc-message` header value. It must fall
/// back to the status-mapped default rather than emitting raw bytes or a
/// U+FFFD-mangled decode, and the drop must be visible in the access log.
#[tokio::test]
async fn err_response_on_grpc_route_replaces_non_utf8_body_and_marks_it() {
    let (mut session, mut client) = plugin_test_session().await;
    let mut ctx = EdgionHttpContext::default();
    ctx.request_info.is_grpc_request = true;
    let mut runtime = PluginRuntime::new();
    runtime.add_request_filter(Box::new(FixedResultFilter(PluginRunningResult::ErrResponse {
        status: 403,
        body: Some(Bytes::from_static(&[0x89, 0x50, 0x4e, 0x47, 0xff, 0x00])),
    })));

    runtime.run_request_plugins(&mut session, &mut ctx).await;
    let bytes = read_client_response(&mut client).await;
    let raw = String::from_utf8_lossy(&bytes).into_owned();

    let (expected_status, default_msg) = http_to_grpc_status(403);
    assert_eq!(ctx.request_info.grpc_status(), Some(expected_status));
    assert!(
        raw.contains(&format!("grpc-message: {default_msg}")),
        "non-utf8 body must fall back to the mapped default; got: {raw}"
    );
    // Neither the raw bytes nor a lossy decode may reach the wire.
    assert!(
        !bytes.windows(4).any(|w| w == [0x89, 0x50, 0x4e, 0x47]),
        "raw body bytes must not reach the trailer"
    );
    assert!(!raw.contains('\u{FFFD}'), "no lossy replacement characters on the wire");
    assert_eq!(
        ctx.diagnostics
            .entries()
            .iter()
            .filter(|e| **e == RequestDiagnostic::Error(EdgionErrorCode::PluginGrpcMessageBodyNotUtf8))
            .count(),
        1,
        "the dropped body must be recorded exactly once"
    );
}

#[tokio::test]
async fn err_grpc_error_writer_failure_preserves_both_statuses() {
    let (mut session, client) = plugin_test_session().await;
    drop(client);
    let mut ctx = EdgionHttpContext::default();
    ctx.request_info.is_grpc_request = true;
    let mut runtime = PluginRuntime::new();
    runtime.add_request_filter(Box::new(FixedResultFilter(PluginRunningResult::ErrGrpcError {
        grpc_status: 7,
        message: Some("denied".to_string()),
    })));

    runtime.run_request_plugins(&mut session, &mut ctx).await;

    assert_eq!(ctx.final_downstream_status(), Some(200));
    assert_eq!(ctx.request_info.grpc_status(), Some(7));
    assert_eq!(client_closed_count(&ctx), 1);
}

#[tokio::test]
async fn self_written_writer_failure_records_client_closed() {
    let (mut session, client) = plugin_test_session().await;
    let mut ctx = EdgionHttpContext::default();
    let mut runtime = PluginRuntime::new();
    runtime.add_request_filter(Box::new(SelfWritingFilter {
        client: Mutex::new(Some(client)),
    }));

    runtime.run_request_plugins(&mut session, &mut ctx).await;

    assert_eq!(ctx.final_downstream_status(), Some(401));
    assert_eq!(client_closed_count(&ctx), 1);
}

#[tokio::test]
async fn waf_request_runner_emits_only_the_dedicated_summary() {
    let (mut session, _client) = plugin_test_session().await;
    let mut runtime = PluginRuntime::new();
    runtime
        .add_waf(&WafConfig {
            mode: edgion_resources::resources::edgion_plugins::WafMode::On,
            priority: 12,
            ..crate::plugins::http::waf::fixture::config("SecAction \"id:1,phase:1,pass,log\"\n")
        })
        .unwrap();
    let candidate = runtime.waf_candidate().unwrap();
    let mut ctx = EdgionHttpContext::default();
    assert!(ctx.select_waf(Some(crate::ctx::WafSelection::new(
        candidate.owner(),
        crate::ctx::WafLogSource::Route,
        candidate.priority(),
        candidate.mode(),
    ))));

    runtime.run_request_plugins(&mut session, &mut ctx).await;

    assert!(ctx.stage_logs().is_empty());
    let waf = serde_json::to_value(ctx.waf_access_log().unwrap()).unwrap();
    assert_eq!(waf["source"], "route");
    assert_eq!(waf["priority"], 12);
    assert_eq!(waf["phases"]["request_headers"]["findings"], 1);
    assert_eq!(waf["findings"][0]["rule_id"], 1);
}

#[test]
fn invalid_update_policy_uses_plugin_variants_and_strictest_policy_wins() {
    let dsl = EdgionPlugin::Dsl(DslConfig::default());
    let key_auth = EdgionPlugin::KeyAuth(KeyAuthConfig::default());
    let mut invalid = InvalidPlugins::default();

    invalid.record(&dsl);
    invalid.record(&dsl);
    assert_eq!(invalid.update_policy(), Some(InvalidUpdatePolicy::RetainPrevious));

    invalid.record(&key_auth);
    invalid.record(&dsl);
    assert_eq!(invalid.update_policy(), Some(InvalidUpdatePolicy::ReplaceFailClosed));
}

fn json_schema_entry(
    body: Option<edgion_resources::resources::edgion_plugins::BodyRequirement>,
    enabled: bool,
) -> RequestFilterEntry {
    use edgion_resources::resources::edgion_plugins::JsonSchemaValidationConfig;
    use serde_json::json;

    let mut entry = RequestFilterEntry::with_enable(
        EdgionPlugin::JsonSchemaValidation(JsonSchemaValidationConfig {
            schema: json!({"type": "object"}),
        }),
        enabled,
    );
    entry.body = body;
    entry
}

fn graphql_entry(
    body: Option<edgion_resources::resources::edgion_plugins::BodyRequirement>,
    enabled: bool,
) -> RequestFilterEntry {
    let config = serde_json::from_value(serde_json::json!({
        "schema":"type Query { name: String }",
        "redisRef":"default/redis",
        "policies":[{"rate":100,"interval":"1s"}]
    }))
    .unwrap();
    let mut entry = RequestFilterEntry::with_enable(EdgionPlugin::GraphqlRateLimit(config), enabled);
    entry.body = body;
    entry
}

#[test]
fn graphql_body_validation_is_identical_on_controller_and_gateway() {
    use edgion_resources::resources::edgion_plugins::{BodyReadFailureMode, BodyRequirement, EdgionPlugins};
    for body in [
        BodyRequirement {
            max_body_size: Some("65k".into()),
            ..Default::default()
        },
        BodyRequirement {
            max_body_size: Some("0".into()),
            ..Default::default()
        },
        BodyRequirement {
            conditions: Some(Default::default()),
            ..Default::default()
        },
        BodyRequirement {
            on_read_failure: BodyReadFailureMode::FailOpen,
            ..Default::default()
        },
    ] {
        let entry = graphql_entry(Some(body), true);
        let resource: EdgionPlugins = serde_json::from_value(serde_json::json!({
            "apiVersion":"edgion.io/v1", "kind":"EdgionPlugins",
            "metadata":{"name":"test-plugins", "namespace":"default"},
            "spec":{"requestPlugins":[entry.clone()]}
        }))
        .unwrap();
        let expected = resource.validate_plugins();
        let mut runtime = PluginRuntime::new();
        let actual = runtime.add_resource_filters_with_cache(&resource, &mut EntryCache::default());
        assert!(!expected.is_empty());
        assert_eq!(actual, expected);
        assert_sealed_invalid(&mut runtime);
    }
    let disabled = graphql_entry(
        Some(BodyRequirement {
            max_body_size: Some("invalid".into()),
            ..Default::default()
        }),
        false,
    );
    let mut runtime = PluginRuntime::new();
    assert!(runtime
        .add_from_request_filters(&[disabled], "default", "test-plugins")
        .is_empty());
    assert_eq!(runtime.request_plugins_count(), 0);
}

fn form_json_entry(
    direction: edgion_resources::resources::edgion_plugins::FormJsonDirection,
    body: Option<edgion_resources::resources::edgion_plugins::BodyRequirement>,
) -> RequestFilterEntry {
    use edgion_resources::resources::edgion_plugins::FormJsonTransformConfig;

    let mut entry = RequestFilterEntry::new(EdgionPlugin::FormJsonTransform(FormJsonTransformConfig { direction }));
    entry.body = body;
    entry
}

fn assert_sealed_invalid(runtime: &mut PluginRuntime) {
    runtime.seal_fail_closed();
    assert_eq!(
        runtime.request_plugins_iter().next().map(|filter| filter.name()),
        Some("RejectInvalidConfig")
    );
}

#[test]
fn entry_scope_distinguishes_entries_and_resources() {
    // Two entries of one resource, and the same entry position in another
    // resource, must never share a scope.
    assert_eq!(
        crate::plugins::common::entry_scope("default/api-limiter", None, 0),
        "default/api-limiter/#0"
    );
    assert_ne!(
        crate::plugins::common::entry_scope("default/api-limiter", None, 0),
        crate::plugins::common::entry_scope("default/api-limiter", None, 1)
    );
    assert_ne!(
        crate::plugins::common::entry_scope("default/api-limiter", None, 0),
        crate::plugins::common::entry_scope("other/api-limiter", None, 0)
    );
    // An alias pins the scope across entry reordering, and cannot collide
    // with the index form of another entry.
    assert_eq!(
        crate::plugins::common::entry_scope("default/api-limiter", Some("tenant"), 3),
        "default/api-limiter/tenant"
    );
    assert_ne!(
        crate::plugins::common::entry_scope("default/api-limiter", Some("1"), 0),
        crate::plugins::common::entry_scope("default/api-limiter", None, 1)
    );
}

#[tokio::test]
async fn add_from_request_filters_defers_hmac_body_capture() {
    // HMAC owns its resolved body requirement instead of using the generic
    // eager gate. A malformed Authorization header must be rejected before
    // any request-body capture is attempted.
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::plugins::runtime::traits::test_helpers::setup_header_mocks;
    use edgion_resources::resources::HmacAuthConfig;

    let cfg = HmacAuthConfig {
        match_config: edgion_resources::resources::HmacMatchConfig {
            validate_request_body: true,
            ..Default::default()
        },
        anonymous: Some("anon".to_string()),
        ..Default::default()
    };
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(
        &[RequestFilterEntry::new(EdgionPlugin::HmacAuth(cfg))],
        "default",
        "test-plugins",
    );
    assert!(errors.is_empty(), "unexpected build errors: {errors:?}");

    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");
    assert_eq!(filter.name(), "HmacAuth", "gate must be transparent to name()");

    let mut session = MockPluginSession::new();
    session.expect_get_method().return_const("POST".to_string());
    setup_header_mocks(&mut session, &[("authorization", "malformed")]);
    session.expect_ensure_request_body().times(0);
    session.expect_write_response_header().returning(|_, _| Ok(()));
    session.expect_write_response_body().returning(|_, _| Ok(()));
    session.expect_shutdown().returning(|| {});

    let mut log = PluginLog::new("HmacAuth");
    let result = filter.run_request(&mut session, &mut log).await;
    assert_eq!(
        result,
        PluginRunningResult::ErrTerminateRequest,
        "HMAC must reject malformed authentication before capturing the body"
    );
}

#[tokio::test]
async fn json_schema_validation_gate_captures_without_materializing() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::EdgionHttpContext;
    use edgion_resources::resources::edgion_plugins::JsonSchemaValidationConfig;
    use serde_json::json;

    let entry = RequestFilterEntry::new(EdgionPlugin::JsonSchemaValidation(JsonSchemaValidationConfig {
        schema: json!({"type": "object"}),
    }));
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[entry], "default", "test-plugins");
    assert!(errors.is_empty(), "unexpected build errors: {errors:?}");

    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");
    assert_eq!(filter.name(), "JsonSchemaValidation");

    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(EdgionHttpContext::new());
    session.expect_claim_json_schema_validation().return_const(true);
    session.expect_declares_body().return_const(Some(false));
    session
        .expect_ensure_request_body()
        .with(mockall::predicate::eq(Some(32 * 1024 * 1024)))
        .return_once(|_| Ok(0));
    session
        .expect_request_body_available_len()
        .with(mockall::predicate::eq(true))
        .return_const(Ok(0));

    let mut log = PluginLog::new("JsonSchemaValidation");
    assert_eq!(
        filter.run_request(&mut session, &mut log).await,
        PluginRunningResult::ErrResponse {
            status: 400,
            body: Some(Bytes::from_static(b"Invalid request body")),
        }
    );
}

#[test]
fn form_json_runtime_builds_and_rejects_fail_open_without_controller() {
    use edgion_resources::resources::edgion_plugins::{BodyReadFailureMode, BodyRequirement, FormJsonDirection};

    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(
        &[form_json_entry(FormJsonDirection::FormToJson, None)],
        "default",
        "test-plugins",
    );
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        runtime.request_plugins_iter().next().map(|filter| filter.name()),
        Some("FormJsonTransform")
    );

    let body = BodyRequirement {
        on_read_failure: BodyReadFailureMode::FailOpen,
        ..BodyRequirement::default()
    };
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(
        &[form_json_entry(FormJsonDirection::JsonToForm, Some(body))],
        "default",
        "test-plugins",
    );
    assert_eq!(
        errors,
        vec!["requestPlugins[0] (FormJsonTransform): body.onReadFailure must be failClose"]
    );
    assert_eq!(runtime.request_plugins_count(), 0);
    assert_sealed_invalid(&mut runtime);
}

#[tokio::test]
async fn form_json_stock_gate_fails_before_header_or_body_mutation() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::request_body::BodyReadError;
    use crate::EdgionHttpContext;
    use edgion_resources::resources::edgion_plugins::FormJsonDirection;

    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(
        &[form_json_entry(FormJsonDirection::FormToJson, None)],
        "default",
        "test-plugins",
    );
    assert!(errors.is_empty(), "{errors:?}");
    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");

    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(EdgionHttpContext::new());
    session
        .expect_ensure_request_body()
        .with(mockall::predicate::eq(Some(32 * 1024 * 1024)))
        .return_once(|_| Err(BodyReadError::Unimplemented));
    session
        .expect_record_error()
        .with(mockall::predicate::eq(
            edgion_resources::EdgionErrorCode::BodyReadUnimplemented,
        ))
        .return_const(());
    session.expect_request_header_values().times(0);
    session.expect_read_request_body().times(0);
    session.expect_overwrite_request_body().times(0);
    session.expect_set_request_header().times(0);
    let mut log = PluginLog::new(filter.name());

    assert_eq!(
        filter.run_request(&mut session, &mut log).await,
        PluginRunningResult::ErrResponse {
            status: 500,
            body: None,
        }
    );
}

#[test]
fn json_schema_invalid_body_rules_seal_fail_closed() {
    use edgion_resources::resources::edgion_plugins::BodyRequirement;

    let cases = [
        (
            BodyRequirement {
                max_body_size: Some("invalid".to_string()),
                ..BodyRequirement::default()
            },
            "invalid body.maxBodySize",
        ),
        (
            BodyRequirement {
                max_body_size: Some("0".to_string()),
                ..BodyRequirement::default()
            },
            "must be greater than 0",
        ),
        (
            BodyRequirement {
                max_body_size: Some((1024 * 1024 + 1).to_string()),
                ..BodyRequirement::default()
            },
            "must not exceed 1MiB",
        ),
        (
            BodyRequirement {
                conditions: Some(Default::default()),
                ..BodyRequirement::default()
            },
            "conditions are not supported",
        ),
    ];

    for (body, expected_error) in cases {
        let expected_errors: Vec<String> =
            edgion_resources::resources::edgion_plugins::bounded_structured_body_validation_errors(&body)
                .into_iter()
                .map(|error| format!("requestPlugins[0] (JsonSchemaValidation): {error}"))
                .collect();
        let mut runtime = PluginRuntime::new();
        let errors =
            runtime.add_from_request_filters(&[json_schema_entry(Some(body), true)], "default", "test-plugins");
        assert_eq!(errors, expected_errors, "Gateway must mirror canonical body errors");
        assert!(
            errors.iter().any(|error| error.contains(expected_error)),
            "expected {expected_error:?}, got {errors:?}"
        );
        assert_eq!(runtime.request_plugins_count(), 0);
        assert_sealed_invalid(&mut runtime);
    }
}

#[test]
fn proxy_rewrite_bounded_body_validation_matches_consumption() {
    use edgion_resources::resources::edgion_plugins::{
        BodyRequirement, JsonBodyRewrite, JsonPatchOperation, ProxyRewriteConfig,
    };

    let invalid_body = BodyRequirement {
        conditions: Some(Default::default()),
        ..BodyRequirement::default()
    };
    let mut consuming = RequestFilterEntry::new(EdgionPlugin::ProxyRewrite(ProxyRewriteConfig {
        json_body: Some(JsonBodyRewrite {
            operations: vec![JsonPatchOperation::Remove {
                path: "/obsolete".to_string(),
            }],
        }),
        ..Default::default()
    }));
    consuming.body = Some(invalid_body.clone());

    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[consuming], "default", "test-plugins");
    assert_eq!(
        errors,
        vec!["requestPlugins[0] (ProxyRewrite): body: conditions are not supported"]
    );
    assert_eq!(runtime.request_plugins_count(), 0);
    assert_sealed_invalid(&mut runtime);

    let mut uri_only = RequestFilterEntry::new(EdgionPlugin::ProxyRewrite(ProxyRewriteConfig {
        uri: Some("/rewritten".to_string()),
        ..Default::default()
    }));
    uri_only.body = Some(invalid_body);
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[uri_only], "default", "test-plugins");
    assert_eq!(
        errors,
        vec!["requestPlugins[0] (ProxyRewrite): body: plugin does not consume a body"]
    );
    assert!(runtime.invalid_plugins.is_empty());
    assert_eq!(runtime.request_plugins_count(), 1);
}

#[test]
fn multiple_enabled_json_schema_validators_seal_fail_closed() {
    let entries = [json_schema_entry(None, true), json_schema_entry(None, true)];
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&entries, "default", "test-plugins");
    assert_eq!(
        errors,
        vec!["requestPlugins: at most one JsonSchemaValidation plugin is allowed, found 2"]
    );
    assert_sealed_invalid(&mut runtime);
}

#[test]
fn disabled_json_schema_validator_is_inert_for_cardinality() {
    let entries = [json_schema_entry(None, true), json_schema_entry(None, false)];
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&entries, "default", "test-plugins");
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    runtime.seal_fail_closed();
    assert_eq!(runtime.request_plugins_count(), 1);
    assert_eq!(
        runtime.request_plugins_iter().next().map(|filter| filter.name()),
        Some("JsonSchemaValidation")
    );
}

#[test]
fn bypassed_json_schema_is_inert_for_body_validation_and_cardinality() {
    use edgion_resources::resources::edgion_plugins::BodyRequirement;
    let malformed = json_schema_entry(
        Some(BodyRequirement {
            max_body_size: Some("invalid".into()),
            ..Default::default()
        }),
        true,
    );
    let compiled = compile_scoped_request_entries(
        vec![malformed, json_schema_entry(None, true)],
        serde_json::json!([{"name":"http/JsonSchemaValidation","action":"bypass"}]),
    );
    assert!(compiled.preparse_errors.is_empty());
    assert!(compiled.is_activatable);
    assert_eq!(compiled.plugin_runtime.request_plugins_count(), 1);
    assert_eq!(
        compiled.plugin_runtime.request_plugins_iter().next().unwrap().name(),
        "PluginPolicyBypass"
    );
}

#[test]
fn blocked_json_schema_is_inert_for_body_validation_and_cardinality() {
    use edgion_resources::resources::edgion_plugins::BodyRequirement;
    let malformed = json_schema_entry(
        Some(BodyRequirement {
            conditions: Some(Default::default()),
            ..Default::default()
        }),
        true,
    );
    let compiled = compile_scoped_request_entries(
        vec![malformed, json_schema_entry(None, true)],
        serde_json::json!([{"name":"http/JsonSchemaValidation","blockStatus":451}]),
    );
    assert!(compiled.preparse_errors.is_empty());
    assert!(compiled.is_activatable);
    assert_eq!(
        compiled.plugin_runtime.request_plugins_iter().next().unwrap().name(),
        "PluginPolicyBlock"
    );
}

#[tokio::test]
async fn json_schema_default_limit_accepts_exactly_64_kib() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::EdgionHttpContext;
    use bytes::Bytes;

    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[json_schema_entry(None, true)], "default", "test-plugins");
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");

    let mut body = vec![b' '; 64 * 1024];
    body[0] = b'{';
    body[1] = b'}';
    let body = Bytes::from(body);
    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(EdgionHttpContext::new());
    session.expect_claim_json_schema_validation().return_const(true);
    session.expect_declares_body().return_const(Some(true));
    session
        .expect_ensure_request_body()
        .with(mockall::predicate::eq(Some(32 * 1024 * 1024)))
        .return_const(Ok(64 * 1024));
    session
        .expect_request_body_available_len()
        .with(mockall::predicate::eq(false))
        .return_const(Ok(64 * 1024));
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    session.expect_request_header_map().times(1).return_const(headers);
    session
        .expect_read_request_body()
        .with(mockall::predicate::eq(None))
        .return_once(move |_| Ok(body));

    let mut log = PluginLog::new("JsonSchemaValidation");
    assert_eq!(
        filter.run_request(&mut session, &mut log).await,
        PluginRunningResult::Nothing
    );
}

#[tokio::test]
async fn json_schema_default_limit_rejects_64_kib_plus_one_before_materialization() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::EdgionHttpContext;

    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[json_schema_entry(None, true)], "default", "test-plugins");
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");

    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(EdgionHttpContext::new());
    session
        .expect_ensure_request_body()
        .with(mockall::predicate::eq(Some(32 * 1024 * 1024)))
        .return_const(Ok(64 * 1024 + 1));
    session
        .expect_record_error()
        .with(mockall::predicate::eq(
            edgion_resources::EdgionErrorCode::BodyReadTooLarge,
        ))
        .return_once(|_| ());

    let mut log = PluginLog::new("JsonSchemaValidation");
    assert_eq!(
        filter.run_request(&mut session, &mut log).await,
        PluginRunningResult::ErrResponse {
            status: 413,
            body: None,
        }
    );
}

#[tokio::test]
async fn transcoder_body_admission_preserves_json_errors_and_operator_limit() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::request_body::BodyReadError;
    use crate::EdgionHttpContext;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use edgion_resources::grpc_transcoding::GrpcJsonTranscoderConfig;
    use edgion_resources::resources::edgion_plugins::BodyRequirement;

    let config: GrpcJsonTranscoderConfig = serde_json::from_value(serde_json::json!({
        "descriptor": {
            "type": "inline",
            "base64": STANDARD.encode(include_bytes!("../../../../../edgion-tests/proto/grpc_json_transcoding/test.pb"))
        },
        "services": ["test.TestService"]
    }))
    .unwrap();
    for (capture, status, diagnostic) in [
        (Err(BodyReadError::NotBuffered), 500, None),
        (
            Err(BodyReadError::StorageFailure),
            500,
            Some(edgion_resources::EdgionErrorCode::BodyCaptureStorageFailed),
        ),
        (
            Err(BodyReadError::BufferLimitExceeded {
                limit: 32 * 1024 * 1024,
            }),
            413,
            Some(edgion_resources::EdgionErrorCode::BodyReadTooLarge),
        ),
        (Ok(33), 413, Some(edgion_resources::EdgionErrorCode::BodyReadTooLarge)),
    ] {
        let mut entry = RequestFilterEntry::new(EdgionPlugin::GrpcJsonTranscoder(config.clone()));
        entry.body = Some(BodyRequirement {
            max_body_size: Some("32".into()),
            ..BodyRequirement::fail_close()
        });
        let mut runtime = PluginRuntime::new();
        assert!(runtime
            .add_from_request_filters(&[entry], "default", "test-transcoder")
            .is_empty());
        let filter = runtime.request_plugins_iter().next().unwrap();
        let mut session = MockPluginSession::new();
        session.expect_grpc_transcoding_allowed().times(1).return_const(true);
        session.expect_get_method().return_const("POST".to_string());
        session.expect_get_path().return_const("/v1/hello".to_string());
        session.expect_get_wire_path().return_const("/v1/hello".to_string());
        session.expect_request_query().return_const(None);
        session.expect_ctx().return_const(EdgionHttpContext::new());
        session
            .expect_ensure_request_body()
            .with(mockall::predicate::eq(Some(32 * 1024 * 1024)))
            .times(1)
            .return_once(move |_| capture);
        session
            .expect_set_response_header()
            .with(
                mockall::predicate::eq("content-type"),
                mockall::predicate::eq("application/json"),
            )
            .times(1)
            .return_once(|_, _| Ok(()));
        if let Some(diagnostic) = diagnostic {
            session
                .expect_record_error()
                .with(mockall::predicate::eq(diagnostic))
                .times(1)
                .return_const(());
        }
        let mut log = PluginLog::new("GrpcJsonTranscoder");
        assert_eq!(
            filter.run_request(&mut session, &mut log).await,
            PluginRunningResult::ErrResponse {
                status,
                body: Some(bytes::Bytes::from_static(
                    b"{\"error\":\"gRPC transcoding request failed\"}"
                )),
            }
        );
    }
}

#[tokio::test]
async fn transcoder_current_query_binding_precedes_body_capture() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::request_body::BodyReadError;
    use crate::EdgionHttpContext;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use edgion_resources::grpc_transcoding::GrpcJsonTranscoderConfig;

    let config: GrpcJsonTranscoderConfig = serde_json::from_value(serde_json::json!({
        "descriptor": {
            "type": "inline",
            "base64": STANDARD.encode(include_bytes!("../../../../../edgion-tests/proto/grpc_json_transcoding/test.pb"))
        },
        "services": ["test.TestService"]
    }))
    .unwrap();
    let mut runtime = PluginRuntime::new();
    assert!(runtime
        .add_from_request_filters(
            &[RequestFilterEntry::new(EdgionPlugin::GrpcJsonTranscoder(config))],
            "default",
            "query-transcoder",
        )
        .is_empty());
    let filter = runtime.request_plugins_iter().next().unwrap();
    for (query, status) in [
        (None, 500),
        (Some(""), 500),
        (Some("count=%33"), 500),
        (Some("count=1&count=2"), 400),
        (Some("count=%GG"), 400),
    ] {
        let mut session = MockPluginSession::new();
        session.expect_grpc_transcoding_allowed().times(1).return_const(true);
        session.expect_get_method().return_const("GET".to_string());
        session.expect_get_path().return_const("/v1/numbers".to_string());
        session.expect_get_wire_path().return_const("/v1/numbers".to_string());
        session.expect_get_query().never();
        session.expect_request_query().times(1).return_const(query);
        session.expect_ctx().return_const(EdgionHttpContext::new());
        if status == 500 {
            session
                .expect_ensure_request_body()
                .times(1)
                .return_once(|_| Err(BodyReadError::NotBuffered));
        } else {
            session.expect_ensure_request_body().never();
        }
        session
            .expect_set_response_header()
            .with(
                mockall::predicate::eq("content-type"),
                mockall::predicate::eq("application/json"),
            )
            .times(1)
            .return_once(|_, _| Ok(()));
        let mut log = PluginLog::new("GrpcJsonTranscoder");
        assert_eq!(
            filter.run_request(&mut session, &mut log).await,
            PluginRunningResult::ErrResponse {
                status,
                body: Some(bytes::Bytes::from_static(
                    b"{\"error\":\"gRPC transcoding request failed\"}"
                )),
            },
            "query={query:?}",
        );
    }
}

#[tokio::test]
async fn request_body_buffer_fails_closed_when_capture_is_unimplemented() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::request_body::BodyReadError;
    use crate::EdgionHttpContext;

    let entry = RequestFilterEntry::new(EdgionPlugin::RequestBodyBuffer(Default::default()));
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[entry], "default", "test-plugins");
    assert!(errors.is_empty(), "unexpected build errors: {errors:?}");

    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");
    assert_eq!(filter.name(), "RequestBodyBuffer");

    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(EdgionHttpContext::new());
    session
        .expect_ensure_request_body()
        .withf(|max_bytes| *max_bytes == Some(32 * 1024 * 1024))
        .returning(|_| Err(BodyReadError::Unimplemented));
    session
        .expect_record_error()
        .withf(|status| *status == edgion_resources::EdgionErrorCode::BodyReadUnimplemented)
        .times(1)
        .returning(|_| ());

    let mut log = PluginLog::new("RequestBodyBuffer");
    let result = filter.run_request(&mut session, &mut log).await;
    assert_eq!(
        result,
        PluginRunningResult::ErrResponse {
            status: 500,
            body: None
        }
    );
}

#[tokio::test]
#[cfg(feature = "wasm")]
async fn add_from_request_filters_wraps_wasm_with_operator_body() {
    // Wasm has no INTRINSIC body_requirement() (the guest's hooks are only
    // known after module load), so it opts into request buffer mode purely
    // through an operator `body:` block on the entry. Proof, mirroring the
    // HMAC case above: with `body:` set, the built filter must force-read
    // the body (the mock returns Unimplemented) and fail-close 500 BEFORE ever
    // reaching WasmPlugin's own logic (which would otherwise select
    // a missing module and fail differently). If the gate were not wired for
    // Wasm, `read_request_body` would never be called by the gate at all
    // and this assertion would not observe a 500 from the gate.
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::request_body::BodyReadError;
    use crate::EdgionHttpContext;
    use edgion_resources::resources::edgion_plugins::plugin_configs::WasmConfig;
    use edgion_resources::resources::edgion_plugins::BodyRequirement;

    let cfg: WasmConfig = serde_json::from_value(serde_json::json!({"artifactRefs":[{"name":"module"}]})).unwrap();
    let mut entry = RequestFilterEntry::new(EdgionPlugin::Wasm(cfg));
    entry.body = Some(BodyRequirement::fail_close());

    let mut runtime = PluginRuntime::new();
    let mut owner = edgion_resources::EdgionPlugins::new("test-plugins", Default::default());
    owner.metadata.namespace = Some("default".to_string());
    owner.spec.request_plugins = Some(vec![entry]);
    let errors = runtime.add_resource_filters_with_cache(&owner, &mut EntryCache::default());
    assert!(
        errors.is_empty(),
        "operator body: on a Wasm entry must be accepted at admission, got: {errors:?}"
    );

    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");
    assert_eq!(filter.name(), "Wasm", "gate must be transparent to name()");

    let mut session = MockPluginSession::new();
    session.expect_get_method().return_const("POST".to_string());
    session.expect_header_value().returning(|_| None);
    session.expect_ctx().return_const(EdgionHttpContext::new());
    session.expect_record_error().returning(|_| ());
    session
        .expect_read_request_body()
        .returning(|_| Err(BodyReadError::Unimplemented));

    let mut log = PluginLog::new("Wasm");
    let result = filter.run_request(&mut session, &mut log).await;
    assert_eq!(
        result,
        PluginRunningResult::ErrResponse {
            status: 500,
            body: None
        },
        "operator body: on Wasm must actually wrap the plugin in the body gate"
    );
}

#[test]
fn add_from_request_filters_drops_a_duplicate_alias() {
    let mut runtime = PluginRuntime::new();

    let mut first = RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default()));
    first.alias = Some("dup".to_string());
    let mut second = RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default()));
    second.alias = Some("dup".to_string());

    let entries = vec![first, second];
    let errors = runtime.add_from_request_filters(&entries, "default", "test-plugins");

    assert!(
        errors
            .iter()
            .any(|e| e.contains("requestPlugins[1]") && e.contains("duplicate alias 'dup'")),
        "expected a duplicate-alias error for index 1, got: {:?}",
        errors
    );

    // Reporting alone is not enough: lenient admission keeps an
    // `Accepted=False` resource serving, so the duplicate must also be
    // dropped. The second entry then falls back to its `#index` scope
    // instead of sharing the first entry's bucket namespace.
    let mut iter = runtime.request_plugins_iter();
    assert_eq!(iter.next().expect("first wrapper").alias(), Some("dup"));
    assert_eq!(
        iter.next().expect("second wrapper").alias(),
        None,
        "duplicate alias must be dropped, like an invalid one"
    );
}

#[test]
fn add_from_request_filters_reports_alias_validation_error_and_threads_alias() {
    let mut runtime = PluginRuntime::new();

    let mut bad_entry = RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default()));
    bad_entry.alias = Some("with space".to_string());

    let mut good_entry = RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default()));
    good_entry.alias = Some("auth-internal".to_string());

    let entries = vec![bad_entry, good_entry];
    let errors = runtime.add_from_request_filters(&entries, "default", "test-plugins");

    // The bad alias surfaces as a validation error referencing the index and the alias rule.
    assert!(
        errors
            .iter()
            .any(|e| e.contains("requestPlugins[0]") && e.contains("alias")),
        "expected alias error for index 0, got: {:?}",
        errors
    );

    // Both entries are still wrapped (we surface errors but don't drop the entry).
    let mut iter = runtime.request_plugins_iter();
    let first = iter.next().expect("first wrapper");
    // Bad alias is dropped on validation failure so an unvalidated value never reaches the access log.
    assert_eq!(first.alias(), None, "bad alias must be dropped (validation refused)");
    let second = iter.next().expect("second wrapper");
    assert_eq!(second.alias(), Some("auth-internal"));
}

/// Minimal valid `CanaryConfig` (all fields operator-required, no `Default`).
/// Canary is a request-stage plugin whose `dye_capabilities()` include
/// `Success`, so it can carry a request-direction dye rule.
fn canary_config_for_dye_test() -> edgion_resources::resources::edgion_plugins::plugin_configs::CanaryConfig {
    use edgion_resources::resources::edgion_plugins::plugin_configs::{
        CanaryConfig, DynUpstreamTarget, UpstreamFallback,
    };
    use std::collections::HashMap;
    CanaryConfig {
        upstream_priority: 0,
        enable: true,
        active_profile: "stable".to_string(),
        profiles: HashMap::from([(
            "stable".to_string(),
            DynUpstreamTarget {
                name: "app-v1".to_string(),
                namespace: None,
            },
        )]),
        active_profile_ref: None,
        on_invalid: UpstreamFallback::Reject,
    }
}

#[test]
fn add_from_request_filters_compiles_and_threads_dye_plan() {
    use edgion_resources::resources::edgion_plugins::{DyeRule, DyeSuite};

    let mut entry = RequestFilterEntry::new(EdgionPlugin::Canary(canary_config_for_dye_test()));
    entry.dye = Some(DyeSuite {
        request: vec![DyeRule {
            name: "X-Canary-Profile".to_string(),
            on: vec![edgion_resources::resources::edgion_plugins::DyeOutcome::Success],
            value: None,
            conditions: None,
        }],
        response: vec![],
    });

    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[entry], "default", "test-plugins");
    assert!(errors.is_empty(), "unexpected build errors: {errors:?}");

    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");
    let plan = filter.dye_plan().expect("dye plan threaded through the wrapper");
    assert_eq!(plan.type_prefix, "canary");
    assert_eq!(plan.request.len(), 1);
    assert_eq!(plan.request[0].name.as_ref(), "X-Canary-Profile");
    assert!(plan.response.is_empty());
}

#[test]
fn add_from_request_filters_has_no_dye_plan_when_entry_has_none() {
    let entry = RequestFilterEntry::new(EdgionPlugin::Canary(canary_config_for_dye_test()));
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&[entry], "default", "test-plugins");
    assert!(errors.is_empty(), "unexpected build errors: {errors:?}");

    let filter = runtime.request_plugins_iter().next().expect("one wrapped filter");
    assert!(filter.dye_plan().is_none());
}

#[test]
fn csrf_without_resolved_key_fails_validation() {
    use edgion_resources::resources::edgion_plugins::{CsrfConfig, EdgionPlugin};
    // No secret_ref + no resolved_key → rejected.
    let plugin = EdgionPlugin::Csrf(CsrfConfig::default());
    assert!(PluginRuntime::plugin_validation_error(&plugin).is_some());
    // Empty resolved_key → still rejected (the gate is stronger than the shared check).
    let empty_key = EdgionPlugin::Csrf(CsrfConfig {
        resolved_key: Some(String::new()),
        ..Default::default()
    });
    assert!(PluginRuntime::plugin_validation_error(&empty_key).is_some());
    // Non-empty resolved_key → accepted.
    let resolved = EdgionPlugin::Csrf(CsrfConfig {
        resolved_key: Some("k".to_string()),
        ..Default::default()
    });
    assert!(PluginRuntime::plugin_validation_error(&resolved).is_none());
}

#[test]
fn invalid_plugin_config_is_skipped_and_sealed_fail_closed() {
    use edgion_resources::resources::edgion_plugins::ForwardAuthConfig;

    let mut runtime = PluginRuntime::new();

    // Entry 0: invalid config (missing port fails ForwardAuthConfig validation).
    let invalid = RequestFilterEntry::new(EdgionPlugin::ForwardAuth(ForwardAuthConfig::default()));
    // Entry 1: valid config.
    let valid = RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default()));

    let entries = vec![invalid, valid];
    let errors = runtime.add_from_request_filters(&entries, "default", "test-plugins");

    // The invalid plugin is reported against its index.
    assert!(
        errors
            .iter()
            .any(|e| e.contains("requestPlugins[0]") && e.contains("ForwardAuth")),
        "expected ForwardAuth validation error for index 0, got: {:?}",
        errors
    );

    // The invalid plugin is NOT constructed: only the valid entry is in the chain.
    assert_eq!(
        runtime.request_plugins_count(),
        1,
        "invalid plugin must be skipped, not constructed"
    );

    // Sealing prepends a fail-closed RejectFilter so the route returns 500.
    runtime.seal_fail_closed();
    assert_eq!(runtime.request_plugins_count(), 2, "RejectFilter must be prepended");
    let first = runtime.request_plugins_iter().next().expect("reject filter");
    assert_eq!(first.name(), "RejectInvalidConfig");
}

#[test]
fn invalid_edgion_request_transform_is_skipped_and_sealed_fail_closed() {
    let mut runtime = PluginRuntime::new();
    let redirect = serde_json::from_value(serde_json::json!({"scheme": "ftp"})).unwrap();
    let entries = [RequestFilterEntry::new(EdgionPlugin::RequestRedirect(redirect))];

    let errors = runtime.add_from_request_filters(&entries, "default", "transforms");
    assert!(errors
        .iter()
        .any(|error| error.contains("requestPlugins[0]") && error.contains("RequestRedirect")));
    assert_eq!(runtime.request_plugins_count(), 0);

    runtime.seal_fail_closed();
    assert_eq!(runtime.request_plugins_count(), 1);
    assert_eq!(
        runtime.request_plugins_iter().next().map(|filter| filter.name()),
        Some("RejectInvalidConfig")
    );
}

#[test]
fn native_cors_shares_prepared_policy_across_callbacks() {
    let route: HTTPRoute = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"route","namespace":"default"},
        "spec":{"rules":[{"filters":[{"type":"CORS","cors":{"allowOrigins":["https://*.example.com"]}}]}]}
    }))
    .unwrap();
    let runtime = PluginRuntime::from_httproute_filters_for_rule(&route, 0, &Default::default());
    let request = runtime.request_plugins_iter().next().unwrap();
    let response = runtime.upstream_response_plugins_iter().next().unwrap();
    assert!(std::ptr::addr_eq(Arc::as_ptr(request), Arc::as_ptr(response)));
    assert!(runtime.requires_complete_request_body());
    assert!(!runtime.has_upstream_jump_plugin());
}

#[test]
fn cors_token_validation_matches_resource_ingest_and_fail_closed_gate() {
    use edgion_resources::resources::EdgionPlugins;

    for field in ["allowMethods", "allowHeaders", "exposeHeaders"] {
        for (value, enabled, invalid) in [
            ("PROPFIND, custom-Method,", true, false),
            ("X-Name: value", true, true),
            ("X-Name: value", false, false),
        ] {
            let mut config = serde_json::json!({"allowOrigins": "https://example.com"});
            config[field] = serde_json::json!(value);
            let resource: EdgionPlugins = serde_json::from_value(serde_json::json!({
                "apiVersion": "edgion.io/v1",
                "kind": "EdgionPlugins",
                "metadata": {"name": "cors-validation", "namespace": "default"},
                "spec": {"requestPlugins": [{"type": "Cors", "enable": enabled, "config": config}]}
            }))
            .unwrap();
            let ingest_errors = resource.validate_plugins();
            let mut runtime = PluginRuntime::new();
            let build_errors = runtime.add_from_request_filters(
                resource.spec.request_plugins.as_ref().unwrap(),
                "default",
                "cors-validation",
            );
            assert_eq!(ingest_errors, build_errors);
            assert_eq!(!build_errors.is_empty(), invalid);
            assert_eq!(runtime.has_cors(), enabled && !invalid);
            runtime.seal_fail_closed();
            let expected = if invalid {
                Some("RejectInvalidConfig")
            } else if enabled {
                Some("Cors")
            } else {
                None
            };
            assert_eq!(
                runtime.request_plugins_iter().next().map(|filter| filter.name()),
                expected
            );
        }
    }
}

#[test]
fn seal_fail_closed_is_noop_when_all_plugins_valid() {
    let mut runtime = PluginRuntime::new();
    let entries = vec![RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default()))];
    runtime.add_from_request_filters(&entries, "default", "test-plugins");

    runtime.seal_fail_closed();
    assert_eq!(
        runtime.request_plugins_count(),
        1,
        "no RejectFilter when every plugin config is valid"
    );
}

#[test]
fn scoped_restrictions_do_not_instantiate_or_invalidate_entries() {
    use edgion_resources::resources::edgion_plugins::{CorsConfig, MockConfig};
    let compiled = compile_scoped_request_entries(
        vec![
            RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default())),
            RequestFilterEntry::new(EdgionPlugin::Cors(CorsConfig::default())),
            RequestFilterEntry::new(EdgionPlugin::Mock(MockConfig::default())),
        ],
        serde_json::json!([
            {"name":"http/KeyAuth","blockStatus":451},
            {"name":"http/Cors","action":"bypass"}
        ]),
    );
    assert!(compiled.preparse_errors.is_empty());
    assert!(compiled.is_activatable);
    let names: Vec<_> = compiled
        .plugin_runtime
        .request_plugins_iter()
        .map(|p| p.name())
        .collect();
    assert_eq!(names, vec!["PluginPolicyBlock", "PluginPolicyBypass", "Mock"]);
}

#[test]
fn policy_block_gate_precedes_fail_closed_reject() {
    let compiled = compile_scoped_request_entries(
        vec![
            RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default())),
            RequestFilterEntry::new(EdgionPlugin::Dsl(DslConfig {
                source: Some("invalid @@@".into()),
                ..Default::default()
            })),
        ],
        serde_json::json!([{"name":"http/KeyAuth","blockStatus":451}]),
    );
    assert!(!compiled.is_activatable);
    let mut filters = compiled.plugin_runtime.request_plugins_iter();
    assert_eq!(filters.next().unwrap().name(), "PluginPolicyBlock");
    assert_eq!(filters.next().unwrap().name(), "RejectInvalidConfig");
}

#[tokio::test]
async fn policy_bypass_note_cannot_hide_fail_closed_preflight_gate() {
    let compiled = compile_scoped_request_entries(
        vec![
            RequestFilterEntry::new(EdgionPlugin::KeyAuth(KeyAuthConfig::default())),
            RequestFilterEntry::new(EdgionPlugin::Dsl(DslConfig {
                source: Some("invalid @@@".into()),
                ..Default::default()
            })),
        ],
        serde_json::json!([{"name":"http/KeyAuth","action":"bypass"}]),
    );
    assert!(!compiled.is_activatable);
    let names: Vec<_> = compiled
        .plugin_runtime
        .request_plugins_iter()
        .map(|filter| filter.name())
        .collect();
    assert_eq!(names[0], "RejectInvalidConfig");
    assert_eq!(names[1], "PluginPolicyBypass");

    let mut session = session_from_request(
            b"OPTIONS / HTTP/1.1\r\nHost: test\r\nOrigin: https://app.example\r\nAccess-Control-Request-Method: GET\r\n\r\n",
        )
        .await;
    let mut ctx = EdgionHttpContext::default();
    compiled.plugin_runtime.run_preflight_gate(&mut session, &mut ctx).await;

    assert!(ctx.plugin_terminated());
}

#[test]
fn unrestricted_entries_have_no_policy_filters() {
    use edgion_resources::resources::edgion_plugins::MockConfig;

    let normal = RequestFilterEntry::new(EdgionPlugin::Mock(MockConfig::default()));
    let mut runtime = PluginRuntime::new();
    let _ = runtime.add_from_request_filters(&[normal], "default", "test-plugins");
    runtime.seal_fail_closed();
    runtime.seal_plugin_policy();
    assert_eq!(runtime.request_plugins.len(), 1); // just Mock, zero overhead
}

#[test]
fn invalid_response_stage_plugin_seals_request_stage_fail_closed() {
    use edgion_resources::resources::edgion_plugins::{BandwidthLimitConfig, UpstreamResponseBodyFilterEntry};

    let mut runtime = PluginRuntime::new();

    // BandwidthLimit is a body-stage plugin; an empty rate fails its validation.
    let invalid = UpstreamResponseBodyFilterEntry::new(EdgionPlugin::BandwidthLimit(BandwidthLimitConfig {
        rate: String::new(),
        rate_bytes_per_second: None,
    }));
    let errors = runtime.add_from_upstream_response_body_filters(&[invalid], "default");
    assert!(
        errors
            .iter()
            .any(|e| e.contains("responseBodyPlugins[0]") && e.contains("BandwidthLimit")),
        "expected BandwidthLimit validation error, got: {:?}",
        errors
    );

    // The invalid body-stage plugin is skipped, and nothing is in the request stage yet.
    assert_eq!(runtime.upstream_response_body_plugins_count(), 0);
    assert_eq!(runtime.request_plugins_count(), 0);

    // Sealing puts the RejectFilter on the REQUEST stage even though the
    // invalid plugin was a body-stage plugin: the request stage runs before
    // upstream is contacted, so this is the only gate that guarantees a 500.
    runtime.seal_fail_closed();
    assert_eq!(
        runtime.request_plugins_count(),
        1,
        "request-stage RejectFilter must cover body-stage invalid configs"
    );
    let first = runtime.request_plugins_iter().next().expect("reject filter");
    assert_eq!(first.name(), "RejectInvalidConfig");
}

#[test]
fn dsl_construction_failure_seals_fail_closed() {
    use edgion_resources::resources::edgion_plugins::DslConfig;

    let mut runtime = PluginRuntime::new();

    // A DSL config whose source fails to build.
    let bad_dsl = RequestFilterEntry::new(EdgionPlugin::Dsl(DslConfig {
        name: "bad".to_string(),
        source: Some("this is not valid dsl @@@".to_string()),
        bytecode: None,
        ..Default::default()
    }));

    runtime.add_from_request_filters(&[bad_dsl], "default", "test-plugins");

    // A DSL config that fails to build (whether caught by `validation_error()`
    // or by the `Ok(None)` constructor-declined arm) must leave the route
    // sealed fail-closed — assert the end state: a RejectFilter is prepended.
    runtime.seal_fail_closed();
    assert_eq!(
        runtime.request_plugins_count(),
        1,
        "DSL construction failure must seal fail-closed: a RejectFilter must be prepended"
    );
    let first = runtime.request_plugins_iter().next().expect("reject filter");
    assert_eq!(first.name(), "RejectInvalidConfig");
}

#[test]
fn canary_plugin_construction() {
    use edgion_resources::resources::edgion_plugins::plugin_configs::{
        CanaryConfig, DynUpstreamTarget, UpstreamFallback,
    };
    use std::collections::HashMap;

    // Create a minimal valid CanaryConfig (must have at least one profile).
    let mut profiles = HashMap::new();
    profiles.insert(
        "base".to_string(),
        DynUpstreamTarget {
            name: "backend1".to_string(),
            namespace: None,
        },
    );

    let config = CanaryConfig {
        upstream_priority: 0,
        enable: true,
        active_profile: "base".to_string(),
        profiles,
        active_profile_ref: None,
        on_invalid: UpstreamFallback::Reject,
    };

    let plugin = EdgionPlugin::Canary(config);

    // Verify request stage returns Ok(Some(...)).
    let result =
        PluginRuntime::create_request_filter_from_edgion(&plugin, "default", None, "default/test-plugins/#0", None);
    assert!(
        matches!(result, CreateResult::Ok(Some(_))),
        "Canary should construct in request stage"
    );

    // Verify upstream response stage returns WrongStage.
    let result_response = PluginRuntime::create_upstream_response_filter_from_edgion(&plugin, "default");
    assert!(
        matches!(result_response, CreateResult::WrongStage),
        "Canary should not apply to upstream response stage"
    );

    // Verify get_plugin_name works.
    assert_eq!(PluginRuntime::get_plugin_name(&plugin), "Canary");
}

#[test]
fn ai_proxy_is_constructed_only_for_request_stage() {
    use edgion_resources::resources::edgion_plugins::{
        AiBackendSelection, AiBackendSelectionConfig, AiProxyConfig, OnUnknownModel,
    };

    let plugin = EdgionPlugin::AiProxy(AiProxyConfig {
        api: edgion_resources::resources::edgion_plugins::AiApi::OpenaiChat,
        conversion: None,
        usage_observation: edgion_resources::resources::edgion_plugins::AiUsageObservation::Provider,
        backend_selection: AiBackendSelectionConfig {
            selection_type: AiBackendSelection::Weighted,
        },
        inject_usage_tracking: true,
        on_unknown_model: OnUnknownModel::Reject,
        model_routes: Vec::new(),
        token_quota: None,
    });

    let request = PluginRuntime::create_request_filter_from_edgion(
        &plugin,
        "tenant-a",
        plugin.body_requirement(edgion_resources::resources::edgion_plugins::BodyStage::Request),
        "tenant-a/plugins/#0",
        None,
    );
    let CreateResult::Ok(Some(filter)) = request else {
        panic!("AiProxy must construct in request stage");
    };
    assert_eq!(filter.name(), "AiProxy");

    assert!(matches!(
        PluginRuntime::create_upstream_response_filter_from_edgion(&plugin, "tenant-a"),
        CreateResult::WrongStage
    ));
    assert!(matches!(
        PluginRuntime::create_upstream_response_body_filter_from_edgion(&plugin, "tenant-a"),
        CreateResult::WrongStage
    ));
    assert!(matches!(
        PluginRuntime::create_upstream_response_from_edgion(&plugin, "tenant-a"),
        CreateResult::WrongStage
    ));
    assert_eq!(PluginRuntime::get_plugin_name(&plugin), "AiProxy");
}

#[test]
fn dsl_in_sync_response_filter_stage_fails_closed() {
    use edgion_resources::resources::edgion_plugins::{UpstreamResponseEntry, UpstreamResponseFilterEntry};

    let config = after_terminate_dsl_config();
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_upstream_response_filters(
        &[UpstreamResponseFilterEntry::new(EdgionPlugin::Dsl(config.clone()))],
        "default",
    );
    assert_eq!(
        errors,
        vec!["responseHeaderPlugins[0] (Dsl): plugin is not valid for upstream response filter stage"]
    );
    assert_eq!(runtime.upstream_response_plugins_count(), 0);
    assert_eq!(runtime.upstream_response_async_plugins_count(), 0);
    assert_sealed_invalid(&mut runtime);

    let mut runtime = PluginRuntime::new();
    assert!(runtime
        .add_from_upstream_responses(&[UpstreamResponseEntry::new(EdgionPlugin::Dsl(config))], "default")
        .is_empty());
    assert_eq!(runtime.upstream_response_async_plugins_count(), 1);
}

#[tokio::test]
async fn native_guard_invocation_marker_respects_disable_condition_and_policy_bypass() {
    use pingora_core::protocols::http::RequestBodyBuffer;
    use std::sync::atomic::Ordering;
    for variant in ["invoked", "disabled", "condition", "bypass"] {
        let mut entry:RequestFilterEntry=serde_json::from_value(serde_json::json!({"type":"AiGuard","config":{"rules":[{"name":"tripwire","match":{"type":"regex","pattern":"never-present"},"action":"reject"}]}})).unwrap();
        if variant == "disabled" {
            entry.enable = false;
        }
        if variant == "condition" {
            entry.conditions = Some(
                serde_json::from_value(
                    serde_json::json!({"skip":{"allOf":[{"type":"keyExist","key":{"type":"header","name":"host"}}]}}),
                )
                .unwrap(),
            );
        }
        let deny = if variant == "bypass" {
            serde_json::json!([{"name":"http/AiGuard","action":"bypass"}])
        } else {
            serde_json::json!([])
        };
        let compiled = compile_scoped_request_entries(vec![entry], deny);
        assert!(compiled.preparse_errors.is_empty());
        let mut session = session_from_request(b"GET /custom/responses HTTP/1.1\r\nHost: test\r\n\r\n").await;
        let mut ctx = EdgionHttpContext::new();
        ctx.request_info.in_request_body_stage = true;
        let (mut storage, view) = crate::request_body::BodyStorage::new(65536, 1024 * 1024);
        storage.finish().await.unwrap();
        ctx.request_body.install(view);
        compiled
            .plugin_runtime
            .run_request_plugins(&mut session, &mut ctx)
            .await;
        assert_eq!(
            ctx.ai_request_guard_invoked.load(Ordering::Relaxed),
            variant == "invoked"
        );
        assert!(ctx.ai_state.is_none(), "ordinary traffic must not allocate an AI box");
    }
}

#[test]
fn native_mirror_runtime_uses_actual_rule_and_backend_slots() {
    let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({"metadata":{"name":"route","namespace":"app"},"spec":{"rules":[{"filters":[{"type":"RequestMirror","requestMirror":{"backendRef":{"name":"rule-copy","port":80}}}],"backendRefs":[{"name":"primary","port":80,"filters":[{"type":"RequestMirror","requestMirror":{"backendRef":{"name":"backend-copy","port":81}}}]}]}]}})).unwrap();
    let rule = PluginRuntime::from_httproute_filters_for_rule(&route, 0, &MirrorTuning::default());
    let backend = PluginRuntime::from_httproute_filters_for_backend(&route, 0, 0, &MirrorTuning::default());
    assert_eq!(
        rule.request_plugins_iter()
            .filter(|filter| filter.name() == "RequestMirror")
            .count(),
        1
    );
    assert_eq!(
        backend
            .request_plugins_iter()
            .filter(|filter| filter.name() == "RequestMirror")
            .count(),
        1
    );
    let missing = PluginRuntime::from_httproute_filters_for_backend(&route, 0, 9, &MirrorTuning::default());
    assert!(missing
        .request_plugins_iter()
        .all(|filter| filter.name() != "RequestMirror"));
}

#[test]
fn descriptor_actual_owner_gate_precedes_populated_entry_cache_and_detached_factory() {
    use edgion_resources::EdgionPlugins;
    let bytes = include_bytes!("../../../../../edgion-tests/proto/grpc_json_transcoding/test.pb");
    let owner: EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"descriptor-cache","namespace":"apps","uid":"first","generation":1},
        "spec":{"requestPlugins":[{"type":"GrpcJsonTranscoder","config":{
            "descriptor":{"type":"configMapRef","name":"schema","key":"test.pb"},
            "services":["test.TestService"],"resolvedDescriptor":bytes.to_vec()
        }}]}
    }))
    .unwrap();
    let mut cache = EntryCache::default();
    let mut first = PluginRuntime::new();
    assert!(first.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    let first_filter = first.request_plugins_iter().next().unwrap().clone();
    for case in ["owner", "namespace", "name", "key"] {
        let mut invalid = owner.clone();
        let EdgionPlugin::GrpcJsonTranscoder(config) = &mut invalid.spec.request_plugins.as_mut().unwrap()[0].plugin
        else {
            panic!()
        };
        let edgion_resources::grpc_transcoding::GrpcDescriptorSource::ConfigMapRef { name, key } =
            &mut config.descriptor
        else {
            panic!()
        };
        match case {
            "owner" => invalid.metadata.name = Some("bad/name".into()),
            "namespace" => invalid.metadata.namespace = Some("Bad_Namespace".into()),
            "name" => *name = "bad/name".into(),
            _ => key.clear(),
        }
        let mut runtime = PluginRuntime::new();
        assert!(
            !runtime.add_resource_filters_with_cache(&invalid, &mut cache).is_empty(),
            "{case}"
        );
        assert_eq!(runtime.request_plugins_iter().count(), 0, "{case}");
        let prepared = PreparedPluginReferences::from_plugins(&invalid);
        let bindings = prepared.bind(&invalid).unwrap();
        let entry = bindings.request_entries().next().unwrap();
        assert!(GrpcJsonTranscoder::bound_config(&entry).is_err(), "{case}");
        assert!(
            GrpcJsonTranscoder::create(
                &entry,
                edgion_resources::resources::edgion_plugins::BodyRequirement::fail_close()
            )
            .is_none(),
            "{case}"
        );
    }
    let mut resumed = PluginRuntime::new();
    assert!(resumed.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(Arc::ptr_eq(
        &first_filter,
        resumed.request_plugins_iter().next().unwrap()
    ));
    let mut detached = PluginRuntime::new();
    assert!(!detached
        .add_from_request_filters(
            owner.spec.request_plugins.as_ref().unwrap(),
            "apps",
            "apps/descriptor-cache"
        )
        .is_empty());
    assert_eq!(detached.request_plugins_iter().count(), 0);
}

#[test]
fn inline_descriptor_factory_and_unsupported_stage_compiler_errors_remain_unchanged() {
    use base64::Engine;
    use edgion_resources::grpc_transcoding::{GrpcDescriptorSource, GrpcJsonTranscoderConfig};
    let bytes = include_bytes!("../../../../../edgion-tests/proto/grpc_json_transcoding/test.pb");
    let config: GrpcJsonTranscoderConfig = serde_json::from_value(serde_json::json!({
        "descriptor":{"type":"inline","base64":base64::engine::general_purpose::STANDARD.encode(bytes)},
        "services":["test.TestService"]
    }))
    .unwrap();
    let entry = RequestFilterEntry::new(EdgionPlugin::GrpcJsonTranscoder(config.clone()));
    let mut runtime = PluginRuntime::new();
    assert!(runtime
        .add_from_request_filters(&[entry], "apps", "apps/inline")
        .is_empty());
    assert_eq!(
        runtime.request_plugins_iter().next().unwrap().name(),
        "GrpcJsonTranscoder"
    );
    let mut invalid = config;
    invalid.descriptor = GrpcDescriptorSource::Inline {
        base64: "not base64".into(),
    };
    for stage in ["responseHeaderPlugins", "responseBodyPlugins", "asyncResponsePlugins"] {
        let mut wire = serde_json::json!({"metadata":{"name":"inline-owner","namespace":"apps"},"spec":{}});
        wire["spec"][stage] = serde_json::json!([{"type":"GrpcJsonTranscoder","config":invalid}]);
        let owner: edgion_resources::EdgionPlugins = serde_json::from_value(wire).unwrap();
        let expected = owner.validate_plugins();
        assert_eq!(expected.len(), 1);
        assert!(expected[0].ends_with("descriptor base64 is invalid"));
        let compiled = crate::plugins::http::compile_plugins(&owner);
        assert_eq!(compiled.preparse_errors, expected);
        assert!(!compiled.is_activatable);
    }
}

#[test]
fn oidc_provider_urls_have_matching_schema_and_runtime_admission() {
    for (field, url) in [
        ("discovery", "http://idp.test/.well-known/openid-configuration"),
        ("introspectionEndpoint", "http://idp.test/introspect"),
        ("discoveryIssuer", "http://idp.test"),
    ] {
        for allow in [false, true] {
            let mut config = serde_json::json!({
                "discovery":"https://idp.test/.well-known/openid-configuration",
                "clientId":"client", "bearerOnly":true, "verificationMode":"JwksOnly",
            });
            config[field] = serde_json::json!(url);
            if allow {
                config["allowInsecureHttp"] = serde_json::json!(true);
            }
            let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
                "metadata":{"name":"oidc-provider","namespace":"apps"},
                "spec":{"requestPlugins":[{"type":"OpenidConnect","config":config}]}
            }))
            .unwrap();
            let errors = owner.validate_plugins();
            let compiled = crate::plugins::http::compile_plugins(&owner);
            assert_eq!(compiled.preparse_errors, errors);
            assert_eq!(compiled.is_activatable, allow);
            if allow {
                assert!(errors.is_empty());
            } else {
                assert_eq!(errors.len(), 1);
                assert!(errors[0].contains(field) && !errors[0].contains("idp.test"));
            }
        }
    }
}

#[test]
fn authenticated_host_claim_destinations_fail_shared_admission_before_runtime_construction() {
    for (kind, config) in [
        ("JwtAuth", serde_json::json!({"anonymous":"guest"})),
        (
            "OpenidConnect",
            serde_json::json!({
                "discovery":"https://idp.example.com/.well-known/openid-configuration", "clientId":"client",
                "bearerOnly":true, "verificationMode":"JwksOnly"
            }),
        ),
    ] {
        for destination in ["Host", "host", "HOST", "hOsT", "Content-Length", "X-Tenant"] {
            let mut config = config.clone();
            config["claimsToHeaders"] = serde_json::json!({"tenant": destination});
            let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
                "metadata":{"name":"host-claim","namespace":"apps"},
                "spec":{"requestPlugins":[{"type":kind,"config":config}]}
            }))
            .unwrap();
            let errors = owner.validate_plugins();
            let compiled = crate::plugins::http::compile_plugins(&owner);
            assert_eq!(compiled.preparse_errors, errors, "{kind}/{destination}");
            if destination == "X-Tenant" {
                assert!(errors.is_empty(), "{kind}: {errors:?}");
                assert!(compiled.is_activatable);
            } else {
                assert_eq!(
                    errors,
                    vec![format!(
                    "requestPlugins[0] ({kind}): claimsToHeaders cannot target Host or a framing/hop-by-hop header; use a dedicated identity header"
                )]
                );
                assert!(!compiled.is_activatable);
            }
        }
    }
}

#[test]
fn borrowed_rate_dependency_aliases_preserve_original_positions_and_error_precedence() {
    use edgion_resources::resources::edgion_plugins::validate::collect_rate_limit_dependency_errors_with_aliases;
    let source: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"alias-source"},"spec":{"requestPlugins":[
            {"type":"RateLimitLocal","alias":"local","config":{"rate":10,"onLimitExceeded":"Continue"}},
            {"type":"RateLimitRedis","conditions":{"run":{"allOf":[{"type":"rateLimitExceeded","pluginAlias":"local"}]}},"config":{"redisRef":"apps/cache","quotas":[{"name":"default","key":[],"policies":[{"rate":1,"interval":"1h","algorithm":"TokenBucket"}]}]}}
        ]}
    })).unwrap();
    let entries = source.spec.request_plugins.unwrap();
    let prefix = "requestPlugins[1] conditions: rateLimitExceeded.pluginAlias 'local': ";
    for (aliases, expected) in [
        ([Some("local"), None], None),
        (
            [None, None],
            Some("must reference an active RateLimitLocal in the same requestPlugins array"),
        ),
        (
            [Some("local"), Some("local")],
            Some("must reference a unique active alias"),
        ),
        ([None, Some("local")], Some("must reference an earlier entry")),
    ] {
        let mut errors = Vec::new();
        collect_rate_limit_dependency_errors_with_aliases(&entries, |index| aliases[index], &mut errors);
        assert_eq!(
            errors,
            expected
                .map(|error| vec![format!("{prefix}{error}")])
                .unwrap_or_default()
        );
    }
    let mut sanitized = entries.clone();
    sanitized[0].alias = None;
    let mut errors = Vec::new();
    collect_rate_limit_dependency_errors_with_aliases(&sanitized, |index| entries[index].alias.as_deref(), &mut errors);
    assert!(errors.is_empty());
    sanitized[0].enable = false;
    collect_rate_limit_dependency_errors_with_aliases(&sanitized, |index| entries[index].alias.as_deref(), &mut errors);
    assert_eq!(
        errors,
        vec![format!(
            "{prefix}must reference an active RateLimitLocal in the same requestPlugins array"
        )]
    );
}

impl PluginRuntime {
    pub fn add_from_request_filters(
        &mut self,
        entries: &[RequestFilterEntry],
        namespace: &str,
        resource_key: &str,
    ) -> Vec<String> {
        self.add_request_entries(
            entries,
            namespace,
            resource_key,
            &mut EntryCache::default(),
            None,
            None,
            None,
        )
    }
}

#[test]
fn detached_mixed_ip_descriptor_and_mirror_entries_have_no_executable_fallback() {
    let entries: Vec<RequestFilterEntry> = serde_json::from_value(serde_json::json!([
        {"type":"IpRestriction","config":{"allowRefs":[{"name":"nets"}]}},
        {"type":"GrpcJsonTranscoder","config":{"descriptor":{"type":"configMapRef","name":"schema","key":"test.pb"},"services":["test.TestService"]}},
        {"type":"RequestMirror","config":{"backendRef":{"name":"copy","port":80}}}
    ])).unwrap();
    let mut runtime = PluginRuntime::new();
    let errors = runtime.add_from_request_filters(&entries, "apps", "apps/detached");
    for (kind, reason) in [
        ("IpRestriction", "plugin construction failed"),
        ("GrpcJsonTranscoder", "invalid owning descriptor reference"),
        ("RequestMirror", "invalid owning mirror reference"),
    ] {
        assert!(
            errors
                .iter()
                .any(|error| error.contains(kind) && error.contains(reason)),
            "{kind}: {errors:?}"
        );
    }
    assert_eq!(runtime.request_plugins_iter().count(), 0);
}

#[test]
fn config_data_owner_and_target_guards_precede_populated_cache() {
    use edgion_resources::EdgionPlugins;
    for (kind, config) in [
        (
            "RequestAccessPolicy",
            serde_json::json!({"defaultProfile":"base","profiles":{"base":{"requiredRuleGroups":[{"name":"all","anyOfRules":[{"name":"ip","type":"remoteIp","config":{"ipRefs":[{"name":"networks"}]}}]}]}},"activeProfileRef":{"name":"selector"}}),
        ),
        (
            "Canary",
            serde_json::json!({"enable":true,"activeProfile":"base","profiles":{"base":{"name":"backend"}},"activeProfileRef":{"name":"selector"}}),
        ),
        (
            "RegionRoute",
            serde_json::json!({"clusterRegionRef":{"name":"overlay"}}),
        ),
    ] {
        let owner:EdgionPlugins=serde_json::from_value(serde_json::json!({"metadata":{"name":"cache-owner","namespace":"default"},"spec":{"requestPlugins":[{"type":kind,"config":config}]}})).unwrap();
        let mut cache = EntryCache::default();
        let mut first = PluginRuntime::new();
        first.add_resource_filters_with_cache(&owner, &mut cache);
        let pinned = first.request_plugins_iter().next().unwrap().clone();
        let mut invalid = owner.clone();
        let reference = match &mut invalid.spec.request_plugins.as_mut().unwrap()[0].plugin {
            EdgionPlugin::RequestAccessPolicy(c) => c.active_profile_ref.as_mut().unwrap(),
            EdgionPlugin::Canary(c) => c.active_profile_ref.as_mut().unwrap(),
            EdgionPlugin::RegionRoute(c) => &mut c.cluster_region_ref,
            _ => unreachable!(),
        };
        reference.namespace = Some(String::new());
        let mut rebuilt = PluginRuntime::new();
        rebuilt.add_resource_filters_with_cache(&invalid, &mut cache);
        let replacement = rebuilt.request_plugins_iter().next().unwrap();
        assert!(
            !Arc::ptr_eq(&pinned, replacement),
            "{kind}: invalid target cannot reuse executable key"
        );
        invalid.metadata.name = Some("bad/name".into());
        let mut rejected = PluginRuntime::new();
        assert!(!rejected
            .add_resource_filters_with_cache(&invalid, &mut cache)
            .is_empty());
        assert_eq!(rejected.request_plugins_iter().count(), 0);
        assert_eq!(
            first.request_plugins_iter().count(),
            1,
            "pinned generation remains intact"
        );
        let mut detached = PluginRuntime::new();
        assert!(!detached
            .add_from_request_filters(owner.spec.request_plugins.as_ref().unwrap(), "default", "detached")
            .is_empty());
        assert_eq!(detached.request_plugins_iter().count(), 0);
    }
}

#[tokio::test]
async fn invalid_rap_selector_keeps_entry_condition_and_policy_failure_scope() {
    for mode in ["invoked", "condition", "bypass"] {
        let mut entry:RequestFilterEntry=serde_json::from_value(serde_json::json!({"type":"RequestAccessPolicy","config":{
            "defaultProfile":"base","activeProfileRef":{"name":"bad/name"},"profiles":{"base":{"requiredRuleGroups":[{"name":"all","anyOfRules":[{"name":"ip","type":"remoteIp","config":{"ipRefs":[{"name":"networks"}]}}]}]}}
        }})).unwrap();
        if mode == "condition" {
            entry.conditions=Some(serde_json::from_value(serde_json::json!({"run":{"allOf":[{"type":"keyExist","key":{"type":"header","name":"x-run-rap"}}]}})).unwrap());
        }
        let deny = if mode == "bypass" {
            serde_json::json!([{"name":"http/RequestAccessPolicy","action":"bypass"}])
        } else {
            serde_json::json!([])
        };
        let compiled = compile_scoped_request_entries(vec![entry], deny);
        assert!(compiled.is_activatable, "target failure is local to RAP filter");
        assert!(compiled
            .plugin_runtime
            .request_plugins_iter()
            .all(|filter| filter.name() != "RejectInvalidConfig"));
        let (mut session, _client) = plugin_test_session().await;
        let mut ctx = EdgionHttpContext::default();
        compiled
            .plugin_runtime
            .run_request_plugins(&mut session, &mut ctx)
            .await;
        assert_eq!(
            ctx.final_downstream_status(),
            if mode == "invoked" { Some(403) } else { None },
            "{mode}"
        );
    }
}

#[test]
fn graphql_strict_backend_admission_checks_selected_direct_and_pinned_effective_owners() {
    let entry:RequestFilterEntry=serde_json::from_value(serde_json::json!({"type":"AiGuard","config":{"rules":[{"name":"tripwire","match":{"type":"regex","pattern":"never-present"},"action":"reject"}]}})).unwrap();
    let active = compile_scoped_request_entries(vec![entry.clone()], serde_json::json!([]));
    let bypassed = compile_scoped_request_entries(
        vec![entry],
        serde_json::json!([{"name":"http/AiGuard","action":"bypass"}]),
    );
    let ctx = || {
        let mut ctx = EdgionHttpContext::default();
        ctx.try_set_strict_jump(crate::UpstreamJumpTarget::Internal(crate::InternalJumpPreset {
            backend_ref_name: "users".into(),
            backend_ref_namespace: Some("apps".into()),
        }));
        ctx
    };
    assert!(!active.plugin_runtime.backend_compatible(&mut ctx()));
    assert!(bypassed.plugin_runtime.backend_compatible(&mut ctx()));
    assert!(active
        .plugin_runtime
        .backend_compatible(&mut EdgionHttpContext::default()));
    let filter: edgion_resources::HTTPRouteFilter=serde_json::from_value(serde_json::json!({"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"backend"}})).unwrap();
    let owner: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({"apiVersion":"gateway.networking.k8s.io/v1", "kind":"HTTPRoute", "metadata":{"namespace":"apps","name":"test-route"}, "spec":{"rules":[{"backendRefs":[{"name":"backend","port":80,"filters":[filter]}]}]}})).unwrap();
    let backend = PluginRuntime::from_httproute_filters_for_backend(&owner, 0, 0, &Default::default());
    let mut selected = ctx();
    selected.pinned_backend_ext_ref("apps/backend", || Some(Arc::clone(&active.plugin_runtime)));
    assert!(!backend.backend_compatible(&mut selected));
    // An unrelated unselected backend owner never participates in this admission.
    let mut selected = ctx();
    selected.pinned_backend_ext_ref("apps/backend", || Some(Arc::clone(&bypassed.plugin_runtime)));
    selected.pinned_backend_ext_ref("apps/unselected", || Some(Arc::clone(&active.plugin_runtime)));
    assert!(backend.backend_compatible(&mut selected));
}

#[test]
fn actual_dsl_link_sys_source_gate_precedes_shared_entry_cache_in_both_stages() {
    for stage in ["requestPlugins", "asyncResponsePlugins"] {
        let mut owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"cache-owner","namespace":"apps"},"spec":{stage:[{"type":"Dsl","config":{
                "name":"program","source":"return next()","linkSysRefs":[{"namespace":"apps","name":"cache"}]
            }}]}
        }))
        .unwrap();
        let mut detached = PluginRuntime::new();
        let errors = if stage == "requestPlugins" {
            detached.add_from_request_filters(
                owner.spec.request_plugins.as_deref().unwrap(),
                "apps",
                "apps/cache-owner",
            )
        } else {
            detached.add_from_upstream_responses(owner.spec.upstream_response_plugins.as_deref().unwrap(), "apps")
        };
        assert!(errors
            .iter()
            .any(|error| error.contains("invalid owning LinkSys reference")));
        assert_sealed_invalid(&mut detached);
        let mut cache = EntryCache::default();
        let mut first = PluginRuntime::new();
        assert!(first.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
        assert_eq!(first.request_plugins_count(), usize::from(stage == "requestPlugins"));
        assert_eq!(
            first.upstream_response_async_plugins_count(),
            usize::from(stage == "asyncResponsePlugins")
        );
        owner.metadata.name = None;
        let mut next = PluginRuntime::new();
        let errors = next.add_resource_filters_with_cache(&owner, &mut cache);
        assert!(errors
            .iter()
            .any(|error| error.contains("invalid owning LinkSys reference")));
        assert_eq!(
            next.invalid_update_policy(),
            Some(InvalidUpdatePolicy::ReplaceFailClosed)
        );
        assert_eq!(next.request_plugins_count(), 0);
        assert_eq!(next.upstream_response_async_plugins_count(), 0);
        assert_sealed_invalid(&mut next);
    }
}

fn managed_runtime_owner(kind: &str) -> edgion_resources::EdgionPlugins {
    let mut connection =
        serde_json::json!({"target":{"name":"auth","port":8080},"request":{"path":{"template":"/decision"}}});
    if kind == "ForwardAuth" {
        connection["decision"] = serde_json::json!({});
    }
    let config = if kind == "AiGuard" {
        serde_json::json!({"evaluator":connection})
    } else {
        connection
    };
    serde_json::from_value(serde_json::json!({"metadata":{"name":"managed","namespace":"tenant"},"spec":{"requestPlugins":[{"type":kind,"config":config}]}})).unwrap()
}

fn managed_runtime_connection(
    owner: &mut edgion_resources::EdgionPlugins,
) -> &mut edgion_resources::resources::common::ExternalHttpConnection {
    match &mut owner.spec.request_plugins.as_mut().unwrap()[0].plugin {
        EdgionPlugin::ForwardAuth(config) => &mut config.conn,
        EdgionPlugin::Guardrail(config) => &mut config.conn,
        EdgionPlugin::AiGuard(config) => &mut config.evaluator.as_mut().unwrap().conn,
        _ => panic!(),
    }
}

#[test]
fn managed_http_identity_and_tls_gate_precede_cached_success_and_preserve_inert_masks() {
    for kind in ["ForwardAuth", "Guardrail", "AiGuard"] {
        let owner = managed_runtime_owner(kind);
        let mut cache = EntryCache::default();
        let mut first = PluginRuntime::new();
        assert!(
            first.add_resource_filters_with_cache(&owner, &mut cache).is_empty(),
            "{kind}"
        );
        assert_eq!(first.request_plugins_count(), 1);
        assert_eq!(
            first.upstream_response_async_plugins_count(),
            usize::from(kind == "Guardrail")
        );
        if kind == "Guardrail" {
            assert!(matches!(
                first.upstream_response_async_plugins_iter().next().unwrap().log_mode(),
                crate::plugins::runtime::log::PluginLogMode::Companion(_)
            ));
        }
        let mut reused = PluginRuntime::new();
        assert!(reused.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
        assert!(Arc::ptr_eq(
            first.request_plugins_iter().next().unwrap(),
            reused.request_plugins_iter().next().unwrap()
        ));
        for case in ["owner", "target", "tls", "tls_wrong", "url"] {
            let mut invalid = owner.clone();
            match case {
                "owner" => invalid.metadata.name = None,
                "target" => managed_runtime_connection(&mut invalid).target.service.group = Some("other.io".into()),
                "tls" => managed_runtime_connection(&mut invalid).tls = Some(serde_json::from_value(serde_json::json!({"enabled":true,"clientCertificateRef":{"name":"identity"}})).unwrap()),
                "tls_wrong" => managed_runtime_connection(&mut invalid).tls = Some(serde_json::from_value(serde_json::json!({"enabled":true,"clientCertificateRef":{"name":"identity"},"resolvedClientCertificate":{"metadata":{"name":"decoy","namespace":"tenant"},"type":"kubernetes.io/tls","data":{"tls.crt":"ZGVjb3k=","tls.key":"ZGVjb3k="}}})).unwrap()),
                "url" => managed_runtime_connection(&mut invalid).target = serde_json::from_value(serde_json::json!({"url":"https://example.com/path"})).unwrap(),
                _ => panic!(),
            }
            let mut next = PluginRuntime::new();
            assert!(
                !next.add_resource_filters_with_cache(&invalid, &mut cache).is_empty(),
                "{kind}/{case}"
            );
            assert_eq!(
                next.invalid_update_policy(),
                Some(InvalidUpdatePolicy::ReplaceFailClosed)
            );
            assert_eq!(next.request_plugins_count(), 0);
            assert_eq!(next.upstream_response_plugins_count(), 0);
            assert_eq!(next.upstream_response_async_plugins_count(), 0);
            assert_sealed_invalid(&mut next);
            invalid.spec.request_plugins.as_mut().unwrap()[0].enable = false;
            let mut inert = PluginRuntime::new();
            assert!(inert
                .add_resource_filters_with_cache(&invalid, &mut EntryCache::default())
                .is_empty());
            assert_eq!(inert.request_plugins_count(), 0);
        }
        let mut invalid = owner.clone();
        managed_runtime_connection(&mut invalid).target.service.group = Some("other.io".into());
        let entry = invalid.spec.request_plugins.unwrap().remove(0);
        for action in ["bypass", "block"] {
            let scoped = compile_scoped_request_entries(
                vec![entry.clone()],
                serde_json::json!([{"name":format!("http/{kind}"),"action":action}]),
            );
            assert!(scoped.is_activatable, "masked {kind}/{action}");
            assert!(scoped
                .plugin_runtime
                .request_plugins_iter()
                .all(|filter| filter.name() != kind));
        }
    }
}

#[tokio::test]
async fn managed_http_publication_replaces_invalid_authority_recovers_and_keeps_captured_generation() {
    use crate::plugins::http::{compile_plugins, PluginStore};
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use std::collections::{HashMap, HashSet};
    for kind in ["ForwardAuth", "Guardrail", "AiGuard"] {
        let owner = managed_runtime_owner(kind);
        let key = "tenant/managed".to_string();
        let store = PluginStore::new();
        store.apply_delta(
            HashMap::from([(key.clone(), compile_plugins(&owner))]),
            HashMap::new(),
            &HashSet::new(),
        );
        let captured = store.get_plugin_runtime(&key).unwrap();
        assert_eq!(captured.request_plugins_iter().next().unwrap().name(), kind);
        for case in ["group", "url", "tls", "tls_wrong"] {
            let mut invalid = owner.clone();
            let conn = managed_runtime_connection(&mut invalid);
            match case {
                "group" => conn.target.service.group = Some("other.io".into()),
                "url" => conn.target = serde_json::from_value(serde_json::json!({"url":"https://example.com/path"})).unwrap(),
                "tls" => conn.tls = Some(serde_json::from_value(serde_json::json!({"enabled":true,"clientCertificateRef":{"name":"identity"}})).unwrap()),
                "tls_wrong" => conn.tls = Some(serde_json::from_value(serde_json::json!({"enabled":true,"clientCertificateRef":{"name":"identity"},"resolvedClientCertificate":{"metadata":{"name":"decoy","namespace":"tenant"},"type":"kubernetes.io/tls","data":{"tls.crt":"ZGVjb3k=","tls.key":"ZGVjb3k="}}})).unwrap()),
                _ => panic!(),
            }
            let compiled = compile_plugins(&invalid);
            assert!(!compiled.is_activatable);
            assert!(!compiled.retain_previous_on_invalid_update);
            store.apply_delta(
                HashMap::new(),
                HashMap::from([(key.clone(), compiled)]),
                &HashSet::new(),
            );
            let latest = store.scope().http(&key).unwrap();
            assert!(!latest.is_activatable);
            let reject = latest
                .plugin_runtime
                .request_plugins_iter()
                .find(|filter| filter.name() == "RejectInvalidConfig")
                .unwrap();
            let mut session = MockPluginSession::new();
            let mut log = PluginLog::new(reject.name());
            assert!(matches!(
                reject.run_request(&mut session, &mut log).await,
                PluginRunningResult::ErrResponse { status: 500, .. }
            ));
            assert_eq!(captured.request_plugins_iter().next().unwrap().name(), kind);
            store.apply_delta(
                HashMap::new(),
                HashMap::from([(key.clone(), compile_plugins(&owner))]),
                &HashSet::new(),
            );
            assert!(store.scope().http(&key).unwrap().is_activatable);
        }
        store.apply_delta(HashMap::new(), HashMap::new(), &HashSet::from([key.clone()]));
        assert!(store.get_plugin_runtime(&key).is_none());
        assert_eq!(captured.request_plugins_iter().next().unwrap().name(), kind);
    }
}

#[tokio::test]
async fn internal_route_auth_rule_and_backend_generations_seal_failures_and_recover() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use serde_json::json;
    for backend in [false, true] {
        let filter = json!({"type":"ExternalAuth","externalAuth":{"target":{"name":"auth","port":8080},"decision":{}}});
        let rule = if backend {
            json!({"backendRefs":[{"name":"backend","port":80,"filters":[filter]}]})
        } else {
            json!({"filters":[filter]})
        };
        let source = json!({"metadata":{"name":"route","namespace":"tenant"},"spec":{"rules":[rule]}});
        let construct = |value| {
            let route: HTTPRoute = serde_json::from_value(value).unwrap();
            if backend {
                PluginRuntime::from_httproute_filters_for_backend(&route, 0, 0, &MirrorTuning::default())
            } else {
                PluginRuntime::from_httproute_filters_for_rule(&route, 0, &MirrorTuning::default())
            }
        };
        let captured = Arc::new(construct(source.clone()));
        assert_eq!(captured.request_plugins_iter().next().unwrap().name(), "ForwardAuth");
        let pointer = if backend {
            "/spec/rules/0/backendRefs/0/filters/0"
        } else {
            "/spec/rules/0/filters/0"
        };
        for case in [
            "group",
            "url",
            "missing",
            "native",
            "mixed",
            "sidecar",
            "unrelated",
            "pending",
            "template",
            "tls",
            "tls_wrong",
        ] {
            let mut invalid = source.clone();
            let filter = invalid.pointer_mut(pointer).unwrap();
            match case {
                "group" => filter["externalAuth"]["target"]["group"] = "other.io".into(),
                "url" => filter["externalAuth"]["target"] = json!({"url":"https://auth.example/path"}),
                "missing" => {
                    filter.as_object_mut().unwrap().remove("externalAuth");
                }
                "native" => filter["externalAuth"] = json!({"backendRef":{"name":"auth","port":80},"protocol":"HTTP"}),
                "mixed" => filter["externalAuth"]["backendRef"] = json!({"name":"native","port":80}),
                "sidecar" => filter["resolvedExternalAuth"] = json!({"namespace":"other"}),
                "unrelated" => {
                    filter["type"] = "RequestHeaderModifier".into();
                    filter["requestHeaderModifier"] = json!({});
                    filter["resolvedExternalAuth"] = json!({"namespace":"tenant"});
                    filter.as_object_mut().unwrap().remove("externalAuth");
                }
                "template" => {
                    filter["externalAuth"]["request"] = json!({"path":{"template":"/${secretRef:tenant/token:key}"}})
                }
                "pending" => filter["resolvedExternalAuth"] = json!({"namespace":"tenant","error":"unresolved"}),
                "tls" => {
                    filter["externalAuth"]["tls"] = json!({"enabled":true,"clientCertificateRef":{"name":"client"}})
                }
                "tls_wrong" => {
                    filter["externalAuth"]["tls"] = json!({"enabled":true,"clientCertificateRef":{"name":"client"},"resolvedClientCertificate":{"metadata":{"name":"decoy","namespace":"tenant"}}})
                }
                _ => unreachable!(),
            }
            let runtime = construct(invalid);
            let reject = runtime.request_plugins_iter().next().unwrap();
            assert_eq!(reject.name(), "RejectInvalidConfig", "{backend}/{case}");
            let mut session = MockPluginSession::new();
            let mut log = PluginLog::new(reject.name());
            assert!(matches!(
                reject.run_request(&mut session, &mut log).await,
                PluginRunningResult::ErrResponse { status: 500, .. }
            ));
            assert_eq!(captured.request_plugins_iter().next().unwrap().name(), "ForwardAuth");
            assert_eq!(
                construct(source.clone()).request_plugins_iter().next().unwrap().name(),
                "ForwardAuth"
            );
        }
        for value in ["fresh-value", ""] {
            let mut complete = source.clone();
            let filter = complete.pointer_mut(pointer).unwrap();
            filter["externalAuth"]["request"] = json!({"path":{"template":"/${secretRef:tenant/token:key}"}});
            filter["externalAuth"]["resolvedSecrets"] = json!({"tenant/token:key":value});
            assert_eq!(
                construct(complete).request_plugins_iter().next().unwrap().name(),
                "ForwardAuth"
            );
        }
        let mut removed = source;
        let filter_list = if backend {
            "/spec/rules/0/backendRefs/0/filters"
        } else {
            "/spec/rules/0/filters"
        };
        *removed.pointer_mut(filter_list).unwrap() = json!([]);
        assert_eq!(construct(removed).request_plugins_count(), 0);
        assert_eq!(captured.request_plugins_iter().next().unwrap().name(), "ForwardAuth");
    }
}

fn managed_template_owner(kind: &str, material: serde_json::Value) -> edgion_resources::EdgionPlugins {
    let mut wire = serde_json::to_value(managed_runtime_owner(kind)).unwrap();
    let config = &mut wire["spec"]["requestPlugins"][0]["config"];
    let config = if kind == "AiGuard" {
        &mut config["evaluator"]
    } else {
        config
    };
    config["request"] = serde_json::json!({"path":{"template":"/decision/${secretRef:tenant/token:key}/${secretRef:tenant/second:key}"}});
    config["resolvedSecrets"] = material;
    serde_json::from_value(wire).unwrap()
}

#[test]
fn managed_template_missing_material_cannot_replay_cached_success_or_companions() {
    use serde_json::json;
    for kind in ["ForwardAuth", "Guardrail", "AiGuard"] {
        let valid = managed_template_owner(
            kind,
            json!({"tenant/token:key":"first-value","tenant/second:key":"second-value"}),
        );
        let mut cache = EntryCache::default();
        let mut first = PluginRuntime::new();
        assert!(first.add_resource_filters_with_cache(&valid, &mut cache).is_empty());
        let mut reused = PluginRuntime::new();
        assert!(reused.add_resource_filters_with_cache(&valid, &mut cache).is_empty());
        assert!(Arc::ptr_eq(
            first.request_plugins_iter().next().unwrap(),
            reused.request_plugins_iter().next().unwrap()
        ));
        assert_eq!(
            first.upstream_response_async_plugins_count(),
            usize::from(kind == "Guardrail")
        );
        assert_eq!(
            reused.upstream_response_async_plugins_count(),
            first.upstream_response_async_plugins_count()
        );
        if kind == "Guardrail" {
            assert!(Arc::ptr_eq(
                first.upstream_response_async_plugins_iter().next().unwrap(),
                reused.upstream_response_async_plugins_iter().next().unwrap()
            ));
        }
        for material in [
            serde_json::Value::Null,
            json!({}),
            json!({"tenant/token:key":"first-value"}),
            json!({"other/token:key":"distinct-secret-value","tenant/second:key":"second-value"}),
        ] {
            let mut invalid = managed_template_owner(kind, material);
            let mut next = PluginRuntime::new();
            let errors = next.add_resource_filters_with_cache(&invalid, &mut cache);
            assert!(errors
                .iter()
                .any(|error| error == &format!("requestPlugins[0] ({kind}): invalid owning HTTP configuration")));
            assert!(errors
                .iter()
                .all(|error| !error.contains("tenant/token:key") && !error.contains("distinct-secret-value")));
            assert_eq!(
                next.invalid_update_policy(),
                Some(InvalidUpdatePolicy::ReplaceFailClosed)
            );
            assert_eq!(next.request_plugins_count(), 0);
            assert_eq!(next.upstream_response_plugins_count(), 0);
            assert_eq!(next.upstream_response_async_plugins_count(), 0);
            assert_sealed_invalid(&mut next);
            for action in ["bypass", "block"] {
                let entry = invalid.spec.request_plugins.as_ref().unwrap()[0].clone();
                let masked = compile_scoped_request_entries(
                    vec![entry],
                    json!([{"name":format!("http/{kind}"),"action":action}]),
                );
                assert!(masked.is_activatable);
                assert!(masked
                    .plugin_runtime
                    .request_plugins_iter()
                    .all(|filter| filter.name() != kind));
            }
            invalid.spec.request_plugins.as_mut().unwrap()[0].enable = false;
            let mut inert = PluginRuntime::new();
            assert!(inert.add_resource_filters_with_cache(&invalid, &mut cache).is_empty());
            assert_eq!(inert.request_plugins_count(), 0);
            assert_eq!(inert.upstream_response_async_plugins_count(), 0);
        }
    }
    let inline: RequestFilterEntry = serde_json::from_value(json!({"type":"AiGuard","config":{"rules":[{"name":"tripwire","match":{"type":"regex","pattern":"never-present"},"action":"reject"}]}})).unwrap();
    let compiled = compile_scoped_request_entries(vec![inline], json!([]));
    assert!(compiled.is_activatable);
    assert_eq!(
        compiled.plugin_runtime.request_plugins_iter().next().unwrap().name(),
        "AiGuard"
    );
}

#[tokio::test]
async fn managed_template_publication_replaces_missing_material_repairs_and_preserves_captured_arcs() {
    use crate::plugins::http::{compile_plugins, PluginStore};
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use serde_json::json;
    use std::collections::{HashMap, HashSet};
    for kind in ["ForwardAuth", "Guardrail", "AiGuard"] {
        let valid = managed_template_owner(
            kind,
            json!({"tenant/token:key":"first-value","tenant/second:key":"second-value"}),
        );
        let key = "tenant/managed".to_string();
        let store = PluginStore::new();
        let initial = compile_plugins(&valid);
        assert!(initial.is_activatable);
        store.apply_delta(HashMap::from([(key.clone(), initial)]), HashMap::new(), &HashSet::new());
        let captured = store.get_plugin_runtime(&key).unwrap();
        let captured_filter = captured.request_plugins_iter().next().unwrap().clone();
        for material in [
            serde_json::Value::Null,
            json!({}),
            json!({"tenant/token:key":"first-value"}),
            json!({"tenant/token:other":"decoy","tenant/second:key":"second-value"}),
        ] {
            let invalid = compile_plugins(&managed_template_owner(kind, material));
            assert!(!invalid.is_activatable);
            assert!(!invalid.retain_previous_on_invalid_update);
            store.apply_delta(HashMap::new(), HashMap::from([(key.clone(), invalid)]), &HashSet::new());
            let current = store.scope().http(&key).unwrap();
            assert!(!current.is_activatable);
            let reject = current
                .plugin_runtime
                .request_plugins_iter()
                .find(|filter| filter.name() == "RejectInvalidConfig")
                .unwrap();
            let mut session = MockPluginSession::new();
            let mut log = PluginLog::new(reject.name());
            assert!(matches!(
                reject.run_request(&mut session, &mut log).await,
                PluginRunningResult::ErrResponse { status: 500, .. }
            ));
            assert!(Arc::ptr_eq(
                &captured_filter,
                captured.request_plugins_iter().next().unwrap()
            ));
            assert_eq!(captured_filter.name(), kind);
            for value in ["repaired-value", ""] {
                let repaired =
                    managed_template_owner(kind, json!({"tenant/token:key":value,"tenant/second:key":value}));
                store.apply_delta(
                    HashMap::new(),
                    HashMap::from([(key.clone(), compile_plugins(&repaired))]),
                    &HashSet::new(),
                );
                let current = store.scope().http(&key).unwrap();
                assert!(current.is_activatable);
                assert_eq!(
                    current.plugin_runtime.request_plugins_iter().next().unwrap().name(),
                    kind
                );
                assert_eq!(
                    current.plugin_runtime.upstream_response_async_plugins_count(),
                    usize::from(kind == "Guardrail")
                );
            }
        }
        store.apply_delta(HashMap::new(), HashMap::new(), &HashSet::from([key.clone()]));
        assert!(store.get_plugin_runtime(&key).is_none());
        assert!(Arc::ptr_eq(
            &captured_filter,
            captured.request_plugins_iter().next().unwrap()
        ));
        assert_eq!(captured_filter.name(), kind);
    }
}

#[test]
fn backend_mtls_mirror_preflight_survives_entry_reuse() {
    for required in [false, true] {
        let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"auth","namespace":"apps"},
            "spec":{"requestPlugins":[{"type":"HeaderCertAuth","config":{
                "mode":"Connection","requireBackendMtls":required
            }}]}
        }))
        .unwrap();
        let mut cache = EntryCache::default();
        for layer in ["global", "gateway", "route"] {
            let mut runtime = PluginRuntime::new();
            assert!(runtime.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
            let mut ctx = EdgionHttpContext::default();
            let runtime = Arc::new(runtime);
            match layer {
                "global" => ctx.install_resolved_global_plugins(Some(Arc::from([runtime]))),
                "gateway" => ctx.install_resolved_gateway_plugins(Some(Arc::from([runtime]))),
                _ => ctx.install_resolved_route_ext_refs(vec![Some(runtime)]),
            }
            assert_eq!(ctx.backend_mtls_blocks_mirror(), required);
            assert!(!ctx.backend_mtls_required());
        }
    }
}

#[tokio::test]
async fn header_ca_owner_preflight_precedes_cache_and_new_generations_recover() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use base64::Engine;
    use edgion_resources::EdgionPlugins;
    let cert = rcgen::generate_simple_self_signed(vec!["client.example".into()]).unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(cert.cert.der());
    let base = serde_json::json!({"metadata":{"name":"auth","namespace":"apps","uid":"first"},"spec":{
        "requestPlugins":[{"type":"HeaderCertAuth","config":{"mode":"Header","allowAnonymous":true,
            "trustedIpRefs":[{"name":"proxy"}],"certificateHeaderName":"x-client-cert","authFailureDelayMs":0,
            "caSecretRefs":[{"name":"missing"},{"name":"ca"}],
            "resolvedCaSecrets":[{"metadata":{"name":"ca","namespace":"apps","resourceVersion":"7"},"stringData":{"ca.crt":cert.cert.pem()}}]}}]
    }});
    let owner: EdgionPlugins = serde_json::from_value(base.clone()).unwrap();
    let mut cache = EntryCache::default();
    let mut first = PluginRuntime::new();
    assert!(first.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    let first_filter = first.request_plugins_iter().next().unwrap().clone();
    let mut repeated = PluginRuntime::new();
    assert!(repeated.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(Arc::ptr_eq(
        &first_filter,
        repeated.request_plugins_iter().next().unwrap()
    ));

    // Deliberately rejected candidates test the preflight before an occupied slot.
    // Valid source changes below receive a fresh generation-local cache.
    for case in [
        "owner",
        "schema-owner",
        "name",
        "namespace",
        "no-ref",
        "no-material",
        "partial",
    ] {
        let mut candidate = base.clone();
        let config = &mut candidate["spec"]["requestPlugins"][0]["config"];
        match case {
            "name" => config["resolvedCaSecrets"][0]["metadata"]["name"] = serde_json::json!("other"),
            "namespace" => config["resolvedCaSecrets"][0]["metadata"]["namespace"] = serde_json::json!("other"),
            "no-ref" => config["caSecretRefs"] = serde_json::json!([]),
            "no-material" => config["resolvedCaSecrets"] = serde_json::json!([]),
            "partial" => {
                let mut bad = config["resolvedCaSecrets"][0].clone();
                bad["metadata"]["name"] = serde_json::json!("other");
                config["resolvedCaSecrets"].as_array_mut().unwrap().insert(0, bad);
            }
            _ => {}
        }
        if case == "schema-owner" {
            candidate["spec"]["requestPlugins"][0]["config"]["errorStatus"] = serde_json::json!(200);
        }
        if matches!(case, "owner" | "schema-owner") {
            candidate["metadata"]["name"] = serde_json::json!("bad/name");
        }
        let candidate: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        // Seed each independent negative with the same valid original source.
        let mut cache = EntryCache::default();
        let mut valid = PluginRuntime::new();
        assert!(valid.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
        let previous = valid.request_plugins_iter().next().unwrap().clone();
        let mut runtime = PluginRuntime::new();
        let errors = runtime.add_resource_filters_with_cache(&candidate, &mut cache);
        if matches!(case, "owner" | "schema-owner") {
            assert!(!errors.is_empty());
            if case == "schema-owner" {
                assert_eq!(
                    errors,
                    vec!["requestPlugins[0] (HeaderCertAuth): errorStatus must be within 400..=599"]
                );
            }
            assert_eq!(runtime.request_plugins_iter().count(), 0);
            continue;
        }
        assert!(errors.is_empty(), "{case}: {errors:?}");
        let filter = runtime.request_plugins_iter().next().unwrap();
        assert!(!Arc::ptr_eq(&previous, filter), "{case}");
        let mut session = MockPluginSession::new();
        let mut headers = http::HeaderMap::new();
        headers.insert("x-client-cert", http::HeaderValue::from_str(&encoded).unwrap());
        session.expect_request_header_map().return_const(headers);
        // The plugin clears client-supplied identity headers before writing.
        session.expect_ensure_config_data_view().times(1).return_const(());
        session
            .expect_direct_peer_ip()
            .times(1)
            .return_const("192.0.2.10".to_owned());
        session.expect_ip_list_matches().times(1).returning(|_, _| Ok(true));
        session.expect_seal_certificate_header().times(1).returning(|_| Ok(()));
        for name in ["X-Consumer-Username", "X-Client-Cert-Fingerprint", "x-client-cert"] {
            session
                .expect_remove_request_header()
                .withf(move |actual| actual == name)
                .times(1)
                .returning(|_| Ok(()));
        }
        session
            .expect_set_request_header_value()
            .times(2)
            .returning(|_, _| Ok(()));
        let mut log = PluginLog::new("HeaderCertAuth");
        assert_eq!(
            filter.run_request(&mut session, &mut log).await,
            edgion_resources::filters::PluginRunningResult::GoodNext
        );
        assert_eq!(
            log.contains("cert verify:ok"),
            case == "partial",
            "{case}: {}",
            log.render_for_test()
        );
        assert_eq!(log.contains("Allow anonymous"), case != "partial", "{case}");
    }
    for case in ["retarget", "rotation", "restoration", "connection", "disabled"] {
        let mut candidate = base.clone();
        let mut active_encoded = encoded.clone();
        let config = &mut candidate["spec"]["requestPlugins"][0]["config"];
        match case {
            "retarget" => {
                config["caSecretRefs"][1]["name"] = serde_json::json!("next");
                config["resolvedCaSecrets"][0]["metadata"]["name"] = serde_json::json!("next");
            }
            "rotation" => {
                let next = rcgen::generate_simple_self_signed(vec!["next.example".into()]).unwrap();
                active_encoded = base64::engine::general_purpose::STANDARD.encode(next.cert.der());
                config["resolvedCaSecrets"][0]["stringData"]["ca.crt"] = serde_json::json!(next.cert.pem());
            }
            "connection" => {
                config["mode"] = serde_json::json!("Connection");
                config.as_object_mut().unwrap().remove("trustedIpRefs");
                config["caSecretRefs"][0]["name"] = serde_json::json!("bad/name");
                config["resolvedCaSecrets"][0]["metadata"]["name"] = serde_json::json!("other");
            }
            _ => {}
        }
        if case == "disabled" {
            candidate["spec"]["requestPlugins"][0]["enable"] = serde_json::json!(false);
            candidate["metadata"]["name"] = serde_json::json!("bad/name");
        }
        let owner: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        let mut runtime = PluginRuntime::new();
        assert!(
            runtime
                .add_resource_filters_with_cache(&owner, &mut EntryCache::default())
                .is_empty(),
            "{case}"
        );
        assert_eq!(
            runtime.request_plugins_iter().count(),
            usize::from(case != "disabled"),
            "{case}"
        );
        if let Some(filter) = runtime.request_plugins_iter().next() {
            assert!(!Arc::ptr_eq(&first_filter, filter));
            if matches!(case, "retarget" | "rotation" | "restoration") {
                for (certificate, trusted) in
                    std::iter::once((&active_encoded, true)).chain((case == "rotation").then_some((&encoded, false)))
                {
                    let mut session = MockPluginSession::new();
                    let mut headers = http::HeaderMap::new();
                    headers.insert("x-client-cert", http::HeaderValue::from_str(certificate).unwrap());
                    session.expect_request_header_map().return_const(headers);
                    // The plugin clears client-supplied identity headers before writing.
                    session.expect_ensure_config_data_view().times(1).return_const(());
                    session
                        .expect_direct_peer_ip()
                        .times(1)
                        .return_const("192.0.2.10".to_owned());
                    session.expect_ip_list_matches().times(1).returning(|_, _| Ok(true));
                    session.expect_seal_certificate_header().times(1).returning(|_| Ok(()));
                    for name in ["X-Consumer-Username", "X-Client-Cert-Fingerprint", "x-client-cert"] {
                        session
                            .expect_remove_request_header()
                            .withf(move |actual| actual == name)
                            .times(1)
                            .returning(|_| Ok(()));
                    }
                    session
                        .expect_set_request_header_value()
                        .times(2)
                        .returning(|_, _| Ok(()));
                    let mut log = PluginLog::new("HeaderCertAuth");
                    assert_eq!(
                        filter.run_request(&mut session, &mut log).await,
                        edgion_resources::filters::PluginRunningResult::GoodNext
                    );
                    assert_eq!(
                        log.contains("cert verify:ok"),
                        trusted,
                        "{case}: {}",
                        log.render_for_test()
                    );
                    assert_eq!(log.contains("Allow anonymous"), !trusted, "{case}");
                }
            }
        };
    }
}

#[test]
fn oidc_actual_tls_preflight_precedes_cache_and_fresh_generations_recover() {
    use edgion_common::link_sys_core::outbound_tls::{
        outbound_global_default, resolve_validated_outbound_tls, EffectiveCa,
    };
    use edgion_resources::EdgionPlugins;
    let certificate = rcgen::generate_simple_self_signed(vec!["idp.example.com".into()]).unwrap();
    let pem = certificate.cert.pem();
    let secret = k8s_openapi::api::core::v1::Secret {
        metadata: kube::core::ObjectMeta {
            name: Some("ca".into()),
            namespace: Some("apps".into()),
            resource_version: Some("7".into()),
            ..Default::default()
        },
        data: Some(std::collections::BTreeMap::from([(
            "ca.crt".into(),
            k8s_openapi::ByteString(pem.as_bytes().to_vec()),
        )])),
        ..Default::default()
    };
    let base = serde_json::json!({"metadata":{"name":"oidc","namespace":"apps","uid":"first"},"spec":{
        "requestPlugins":[{"type":"OpenidConnect","config":{"discovery":"https://idp.example.com/.well-known/openid-configuration","clientId":"client","bearerOnly":true,
            "tls":{"verify":true,"validation":{"caCertificateRefs":[{"kind":"Secret","name":"ca"}]}},"resolvedCaCertificates":[secret]}}]
    }});
    let owner: EdgionPlugins = serde_json::from_value(base.clone()).unwrap();
    let mut cache = EntryCache::default();
    let mut first = PluginRuntime::new();
    assert!(first.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    let first_filter = first.request_plugins_iter().next().unwrap().clone();
    let mut repeat = PluginRuntime::new();
    assert!(repeat.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(Arc::ptr_eq(
        &first_filter,
        repeat.request_plugins_iter().next().unwrap()
    ));
    for case in ["owner", "material", "retarget", "missing", "schema-owner"] {
        let mut candidate = base.clone();
        match case {
            "owner" | "schema-owner" => candidate["metadata"]["name"] = serde_json::json!("bad/name"),
            "material" => {
                candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"][0]["metadata"]["namespace"] =
                    serde_json::json!("other")
            }
            "retarget" => {
                candidate["spec"]["requestPlugins"][0]["config"]["tls"]["validation"]["caCertificateRefs"][0]["name"] =
                    serde_json::json!("next")
            }
            "missing" => {
                candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"] = serde_json::Value::Null
            }
            _ => {}
        }
        if case == "schema-owner" {
            candidate["spec"]["requestPlugins"][0]["config"]["claimsToHeaders"] =
                serde_json::json!({"sub":"bad header"});
        }
        let candidate: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        let mut invalid = PluginRuntime::new();
        let errors = invalid.add_resource_filters_with_cache(&candidate, &mut cache);
        assert!(!errors.is_empty(), "{case}");
        assert_eq!(invalid.request_plugins_iter().count(), 0, "{case}");
        if case == "schema-owner" {
            assert_eq!(
                errors,
                vec!["requestPlugins[0] (OpenidConnect): claim-to-header destination must be a valid HTTP header name"]
            );
        }
    }
    for case in ["retarget", "rotation", "restoration", "disabled"] {
        let mut candidate = base.clone();
        let mut expected = pem.as_bytes().to_vec();
        if case == "retarget" {
            candidate["spec"]["requestPlugins"][0]["config"]["tls"]["validation"]["caCertificateRefs"][0]["name"] =
                serde_json::json!("next");
            candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"][0]["metadata"]["name"] =
                serde_json::json!("next");
        }
        if case == "rotation" {
            expected = rcgen::generate_simple_self_signed(vec!["next.example.com".into()])
                .unwrap()
                .cert
                .pem()
                .into_bytes();
            candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"][0]["data"]["ca.crt"] =
                serde_json::to_value(k8s_openapi::ByteString(expected.clone())).unwrap();
        }
        if case == "disabled" {
            candidate["spec"]["requestPlugins"][0]["enable"] = serde_json::json!(false);
            candidate["metadata"]["name"] = serde_json::json!("bad/name");
        }
        let candidate: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        let mut fresh = PluginRuntime::new();
        assert!(
            fresh
                .add_resource_filters_with_cache(&candidate, &mut EntryCache::default())
                .is_empty(),
            "{case}"
        );
        assert_eq!(fresh.request_plugins_iter().count(), usize::from(case != "disabled"));
        if case != "disabled" {
            assert!(!Arc::ptr_eq(
                &first_filter,
                fresh.request_plugins_iter().next().unwrap()
            ));
            let prepared = PreparedPluginReferences::from_plugins(&candidate);
            let binding = prepared.bind(&candidate).unwrap();
            let entry = binding.request_entries().next().unwrap();
            let defaults = outbound_global_default();
            let proof = OpenidConnect::validate_tls_entry(&entry, &defaults).unwrap();
            let resolved = resolve_validated_outbound_tls(&proof, true, &defaults).unwrap();
            let EffectiveCa::Custom(bundles) = resolved.ca else {
                panic!("actual CA must remain selected")
            };
            assert_eq!(bundles, vec![expected]);
        }
    }
    assert_eq!(first_filter.name(), "OpenidConnect");
}

#[test]
fn ldap_actual_tls_preflight_precedes_cache_and_fresh_generations_recover() {
    use edgion_common::link_sys_core::outbound_tls::{
        outbound_global_default, resolve_validated_outbound_tls, EffectiveCa,
    };
    use edgion_resources::EdgionPlugins;
    let certificate = rcgen::generate_simple_self_signed(vec!["ldap.example.com".into()]).unwrap();
    let pem = certificate.cert.pem();
    let secret = k8s_openapi::api::core::v1::Secret {
        metadata: kube::core::ObjectMeta {
            name: Some("ca".into()),
            namespace: Some("apps".into()),
            resource_version: Some("7".into()),
            ..Default::default()
        },
        data: Some(std::collections::BTreeMap::from([(
            "ca.crt".into(),
            k8s_openapi::ByteString(pem.as_bytes().to_vec()),
        )])),
        ..Default::default()
    };
    let base = serde_json::json!({"metadata":{"name":"ldap","namespace":"apps","uid":"first"},"spec":{
        "requestPlugins":[{"type":"LdapAuth","config":{"ldapHost":"ldap.example.com","baseDn":"dc=example","attribute":"uid","ldaps":true,
            "tls":{"verify":true,"validation":{"caCertificateRefs":[{"kind":"Secret","name":"ca"}]}},"resolvedCaCertificates":[secret]}}]
    }});
    let owner: EdgionPlugins = serde_json::from_value(base.clone()).unwrap();
    let mut cache = EntryCache::default();
    let mut first = PluginRuntime::new();
    assert!(first.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    let first_filter = first.request_plugins_iter().next().unwrap().clone();
    let mut repeat = PluginRuntime::new();
    assert!(repeat.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(Arc::ptr_eq(
        &first_filter,
        repeat.request_plugins_iter().next().unwrap()
    ));
    for case in ["owner", "material", "retarget", "missing", "schema-owner"] {
        let mut candidate = base.clone();
        match case {
            "owner" | "schema-owner" => candidate["metadata"]["name"] = serde_json::json!("bad/name"),
            "material" => {
                candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"][0]["metadata"]["namespace"] =
                    serde_json::json!("other")
            }
            "retarget" => {
                candidate["spec"]["requestPlugins"][0]["config"]["tls"]["validation"]["caCertificateRefs"][0]["name"] =
                    serde_json::json!("next")
            }
            "missing" => {
                candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"] = serde_json::Value::Null
            }
            _ => {}
        }
        if case == "schema-owner" {
            candidate["spec"]["requestPlugins"][0]["config"]["ldapHost"] = serde_json::json!("");
        }
        let candidate: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        let mut invalid = PluginRuntime::new();
        let errors = invalid.add_resource_filters_with_cache(&candidate, &mut cache);
        assert!(!errors.is_empty(), "{case}");
        assert_eq!(invalid.request_plugins_iter().count(), 0, "{case}");
        if case == "schema-owner" {
            assert_eq!(errors, vec!["requestPlugins[0] (LdapAuth): ldapHost is required"]);
        }
    }
    for case in ["retarget", "rotation", "restoration", "disabled"] {
        let mut candidate = base.clone();
        let mut expected = pem.as_bytes().to_vec();
        if case == "retarget" {
            candidate["spec"]["requestPlugins"][0]["config"]["tls"]["validation"]["caCertificateRefs"][0]["name"] =
                serde_json::json!("next");
            candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"][0]["metadata"]["name"] =
                serde_json::json!("next");
        }
        if case == "rotation" {
            expected = rcgen::generate_simple_self_signed(vec!["next.example.com".into()])
                .unwrap()
                .cert
                .pem()
                .into_bytes();
            candidate["spec"]["requestPlugins"][0]["config"]["resolvedCaCertificates"][0]["data"]["ca.crt"] =
                serde_json::to_value(k8s_openapi::ByteString(expected.clone())).unwrap();
        }
        if case == "disabled" {
            candidate["spec"]["requestPlugins"][0]["enable"] = serde_json::json!(false);
            candidate["metadata"]["name"] = serde_json::json!("bad/name");
        }
        let candidate: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        let mut fresh = PluginRuntime::new();
        assert!(
            fresh
                .add_resource_filters_with_cache(&candidate, &mut EntryCache::default())
                .is_empty(),
            "{case}"
        );
        assert_eq!(fresh.request_plugins_iter().count(), usize::from(case != "disabled"));
        if case != "disabled" {
            assert!(!Arc::ptr_eq(
                &first_filter,
                fresh.request_plugins_iter().next().unwrap()
            ));
            let prepared = PreparedPluginReferences::from_plugins(&candidate);
            let binding = prepared.bind(&candidate).unwrap();
            let entry = binding.request_entries().next().unwrap();
            let defaults = outbound_global_default();
            let proof = LdapAuth::validate_tls_entry(&entry, &defaults).unwrap().unwrap();
            let resolved = resolve_validated_outbound_tls(&proof, true, &defaults).unwrap();
            let EffectiveCa::Custom(bundles) = resolved.ca else {
                panic!("actual CA must remain selected")
            };
            assert_eq!(bundles, vec![expected]);
        }
    }
    assert_eq!(first_filter.name(), "LdapAuth");
}

#[tokio::test]
async fn ext_proc_actual_tls_preflight_precedes_cache_and_fresh_generations_recover() {
    use edgion_common::link_sys_core::outbound_tls::{
        outbound_global_default, resolve_validated_outbound_tls, EffectiveCa,
    };
    use edgion_resources::EdgionPlugins;
    let certificate = rcgen::generate_simple_self_signed(vec!["processor.example".into()]).unwrap();
    let pem = certificate.cert.pem();
    let secret = k8s_openapi::api::core::v1::Secret {
        metadata: kube::core::ObjectMeta {
            name: Some("ca".into()),
            namespace: Some("apps".into()),
            resource_version: Some("7".into()),
            ..Default::default()
        },
        data: Some(std::collections::BTreeMap::from([(
            "ca.crt".into(),
            k8s_openapi::ByteString(pem.as_bytes().to_vec()),
        )])),
        ..Default::default()
    };
    let base = serde_json::json!({"metadata":{"name":"ext-proc","namespace":"apps","uid":"first"},"spec":{
        "requestPlugins":[{"type":"ExtProc","config":{"grpcService":{"target":"runtime-processor.example:9000","tls":{"enabled":true,"verify":true,"validation":{"caCertificateRefs":[{"kind":"Secret","name":"ca"}]},"resolvedCaCertificates":[secret]}}}}]
    }});
    let owner: EdgionPlugins = serde_json::from_value(base.clone()).unwrap();
    let mut cache = EntryCache::default();
    let mut first = PluginRuntime::new();
    assert!(first.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert_eq!(first.upstream_response_async_plugins_count(), 1);
    assert!(matches!(
        first.upstream_response_async_plugins_iter().next().unwrap().log_mode(),
        crate::plugins::runtime::log::PluginLogMode::Companion(_)
    ));
    let first_filter = first.request_plugins_iter().next().unwrap().clone();
    let mut repeat = PluginRuntime::new();
    assert!(repeat.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(Arc::ptr_eq(
        &first_filter,
        repeat.request_plugins_iter().next().unwrap()
    ));
    for case in ["owner", "material", "retarget", "missing", "schema-owner"] {
        let mut candidate = base.clone();
        match case {
            "owner" | "schema-owner" => candidate["metadata"]["name"] = serde_json::json!("bad/name"),
            "material" => {
                candidate["spec"]["requestPlugins"][0]["config"]["grpcService"]["tls"]["resolvedCaCertificates"][0]
                    ["metadata"]["namespace"] = serde_json::json!("other")
            }
            "retarget" => {
                candidate["spec"]["requestPlugins"][0]["config"]["grpcService"]["tls"]["validation"]
                    ["caCertificateRefs"][0]["name"] = serde_json::json!("next")
            }
            "missing" => {
                candidate["spec"]["requestPlugins"][0]["config"]["grpcService"]["tls"]["resolvedCaCertificates"] =
                    serde_json::Value::Null
            }
            _ => {}
        }
        if case == "schema-owner" {
            candidate["spec"]["requestPlugins"][0]["config"]["grpcService"]["target"] = serde_json::json!("");
        }
        let candidate: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        let mut invalid = PluginRuntime::new();
        let errors = invalid.add_resource_filters_with_cache(&candidate, &mut cache);
        assert!(!errors.is_empty(), "{case}");
        assert_eq!(invalid.request_plugins_iter().count(), 0, "{case}");
        if case == "schema-owner" {
            assert_eq!(
                errors,
                vec!["requestPlugins[0] (ExtProc): grpcService.target is required"]
            );
        }
    }
    for case in ["retarget", "rotation", "restoration", "disabled"] {
        let mut candidate = base.clone();
        let mut expected = pem.as_bytes().to_vec();
        if case == "retarget" {
            candidate["spec"]["requestPlugins"][0]["config"]["grpcService"]["tls"]["validation"]["caCertificateRefs"]
                [0]["name"] = serde_json::json!("next");
            candidate["spec"]["requestPlugins"][0]["config"]["grpcService"]["tls"]["resolvedCaCertificates"][0]
                ["metadata"]["name"] = serde_json::json!("next");
        }
        if case == "rotation" {
            expected = rcgen::generate_simple_self_signed(vec!["next.example.com".into()])
                .unwrap()
                .cert
                .pem()
                .into_bytes();
            candidate["spec"]["requestPlugins"][0]["config"]["grpcService"]["tls"]["resolvedCaCertificates"][0]
                ["data"]["ca.crt"] = serde_json::to_value(k8s_openapi::ByteString(expected.clone())).unwrap();
        }
        if case == "disabled" {
            candidate["spec"]["requestPlugins"][0]["enable"] = serde_json::json!(false);
            candidate["metadata"]["name"] = serde_json::json!("bad/name");
        }
        let candidate: EdgionPlugins = serde_json::from_value(candidate).unwrap();
        let mut fresh = PluginRuntime::new();
        assert!(
            fresh
                .add_resource_filters_with_cache(&candidate, &mut EntryCache::default())
                .is_empty(),
            "{case}"
        );
        assert_eq!(fresh.request_plugins_iter().count(), usize::from(case != "disabled"));
        assert_eq!(
            fresh.upstream_response_async_plugins_count(),
            usize::from(case != "disabled")
        );
        if case != "disabled" {
            assert!(!Arc::ptr_eq(
                &first_filter,
                fresh.request_plugins_iter().next().unwrap()
            ));
            let prepared = PreparedPluginReferences::from_plugins(&candidate);
            let binding = prepared.bind(&candidate).unwrap();
            let entry = binding.request_entries().next().unwrap();
            let defaults = outbound_global_default();
            let proof = ExtProc::validate_tls_entry(&entry, &defaults).unwrap().unwrap();
            let resolved = resolve_validated_outbound_tls(&proof, true, &defaults).unwrap();
            let EffectiveCa::Custom(bundles) = resolved.ca else {
                panic!("actual CA must remain selected")
            };
            assert_eq!(bundles, vec![expected]);
        }
    }
    for stage in ["asyncResponsePlugins", "responseHeaderPlugins", "responseBodyPlugins"] {
        let mut misplaced = base.clone();
        let entries = misplaced["spec"]["requestPlugins"].take();
        misplaced["spec"][stage] = entries;
        let misplaced: EdgionPlugins = serde_json::from_value(misplaced).unwrap();
        let compiled = crate::plugins::http::compile_plugins(&misplaced);
        assert!(!compiled.is_activatable, "{stage}");
        assert!(!compiled.preparse_errors.is_empty(), "{stage}");
    }
    assert_eq!(first_filter.name(), "ExtProc");
}

#[test]
#[cfg(feature = "wasm")]
fn wasm_artifact_refs_use_generation_scoped_cache_in_every_hook_mode() {
    for (request_hooks, response) in [
        (true, serde_json::json!({})),
        (true, serde_json::json!({"headers":true})),
        (false, serde_json::json!({"body":true})),
    ] {
        let stage = "requestPlugins";
        let mut value = serde_json::json!({"metadata":{"name":"wasm-test","namespace":"apps"},
        "spec":{"requestPlugins":[{"type":"Wasm","config":{"artifactRefs":[{"name":"module"}]}}]}});
        value["spec"][stage][0]["config"]["requestHooks"] = serde_json::json!(request_hooks);
        value["spec"][stage][0]["config"]["response"] = response;
        let owner: edgion_resources::EdgionPlugins = serde_json::from_value(value.clone()).unwrap();
        let compile = |owner: &edgion_resources::EdgionPlugins, cache: &mut EntryCache| {
            let mut runtime = PluginRuntime::new();
            let errors = runtime.add_resource_filters_with_cache(owner, cache);
            (runtime, errors)
        };
        let mut cache = EntryCache::default();
        let (first, errors) = compile(&owner, &mut cache);
        assert!(errors.is_empty(), "{stage}: {errors:?}");
        assert_eq!(first.request_plugins.len(), 1);
        let (same, errors) = compile(&owner, &mut cache);
        assert!(errors.is_empty());
        assert!(Arc::ptr_eq(&first.request_plugins[0], &same.request_plugins[0]));
        for case in ["empty", "owner", "duplicate", "schema"] {
            let mut bad = value.clone();
            match case {
                "empty" => bad["spec"][stage][0]["config"]["artifactRefs"] = serde_json::json!([]),
                "owner" => bad["metadata"]["name"] = serde_json::Value::Null,
                "duplicate" => {
                    bad["spec"][stage][0]["config"]["artifactRefs"] = serde_json::json!([{"name":"a"},{"name":"a"}])
                }
                "schema" => {
                    bad["metadata"]["name"] = serde_json::Value::Null;
                    bad["spec"][stage][0]["config"]["timeoutMs"] = serde_json::json!(0);
                }
                _ => unreachable!(),
            }
            let bad: edgion_resources::EdgionPlugins = serde_json::from_value(bad).unwrap();
            // Source changes create a new PluginGeneration. Only policy views
            // of that immutable source can share its successful or failed slots.
            let mut invalid_cache = EntryCache::default();
            let (rejected, errors) = compile(&bad, &mut invalid_cache);
            assert_eq!(rejected.request_plugins.len(), 0, "{stage}/{case}");
            assert!(!errors.is_empty(), "{stage}/{case}");
            let (again, cached_errors) = compile(&bad, &mut invalid_cache);
            assert!(again.request_plugins.is_empty(), "{stage}/{case}");
            assert_eq!(cached_errors, errors, "{stage}/{case}");
            if case == "schema" {
                assert!(errors.iter().any(|error| error.contains("timeoutMs")), "{errors:?}");
            }
        }
        // A new valid generation owns a fresh entry cache and private runtime.
        let (restored, errors) = compile(&owner, &mut EntryCache::default());
        assert!(errors.is_empty());
        assert_eq!(restored.request_plugins.len(), 1);
        assert!(!Arc::ptr_eq(&first.request_plugins[0], &restored.request_plugins[0]));
        assert_eq!(first.request_plugins.len(), 1, "captured generation remains owned");
        let mut disabled = value.clone();
        disabled["metadata"]["name"] = serde_json::Value::Null;
        disabled["spec"][stage][0]["enable"] = serde_json::json!(false);
        let disabled: edgion_resources::EdgionPlugins = serde_json::from_value(disabled).unwrap();
        let (inert, errors) = compile(&disabled, &mut EntryCache::default());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(inert.request_plugins.len(), 0);
    }
    let entry: edgion_resources::resources::edgion_plugins::UpstreamResponseEntry =
        serde_json::from_value(serde_json::json!({"type":"Wasm","config":{"artifactRefs":[{"name":"module"}]}}))
            .unwrap();
    let mut unsupported = PluginRuntime::new();
    let errors = unsupported.add_from_upstream_responses(&[entry], "default");
    assert!(!errors.is_empty());
    assert_eq!(unsupported.upstream_response_async_plugins.len(), 0);
}

#[test]
fn waf_hooks_are_not_an_independent_complete_consumer() {
    let config = crate::plugins::http::waf::fixture::config("SecAction \"id:1,phase:1,pass\"\n");
    let mut runtime = PluginRuntime::new();
    runtime.add_waf(&config).unwrap();
    assert!(!runtime.requires_complete_request_body());
    assert!(runtime.requires_complete_backend_body());
    // Classification is explicit installation metadata, never the filter name.
    for stage in 0..3 {
        let mut ordinary = PluginRuntime::new();
        let plugin = WafPlugin::try_new(&config).unwrap();
        match stage {
            0 => ordinary.add_request_filter(Box::new(plugin)),
            1 => ordinary.add_upstream_response_filter(Box::new(plugin)),
            _ => ordinary.add_upstream_response(Box::new(plugin)),
        }
        assert!(ordinary.requires_complete_request_body());
        let outcome = ordinary.into_entry_outcome(vec![]);
        let mut rebuilt = PluginRuntime::new();
        rebuilt.append_entry_bundle(outcome.bundle());
        assert!(rebuilt.requires_complete_request_body());
    }
}

#[test]
fn conditional_consumers_keep_capability_through_entry_cache() {
    for stage in ["requestPlugins", "asyncResponsePlugins", "responseBodyPlugins"] {
        let plugin = if stage == "responseBodyPlugins" {
            serde_json::json!({"type":"BandwidthLimit","config":{"rate":"1mb"}})
        } else {
            serde_json::json!({"type":"Dsl","config":{"name":"reader","source":"return next()"}})
        };
        let mut owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"consumer","namespace":"apps"},"spec":{stage:[plugin]}
        }))
        .unwrap();
        let mut wire = serde_json::to_value(&owner).unwrap();
        wire["spec"][stage][0]["conditions"] =
            serde_json::json!({"run":{"allOf":[{"type":"keyExist","key":{"type":"header","name":"x-run"}}]}});
        owner = serde_json::from_value(wire).unwrap();
        let mut cache = EntryCache::default();
        for _ in 0..2 {
            let mut runtime = PluginRuntime::new();
            let errors = runtime.add_resource_filters_with_cache(&owner, &mut cache);
            assert!(errors.is_empty(), "{stage}: {errors:?}");
            assert_eq!(cache.len(), 1, "{stage}");
            assert!(runtime.requires_complete_request_body(), "{stage}");
        }
    }
}

#[test]
fn required_ip_preflight_covers_short_circuit_outer_skip_and_every_stage_on_retained_runtime() {
    use crate::plugins::runtime::edgion_config_data::EdgionConfigDataStore;
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use edgion_common::conf_sync::traits::ConfHandler;
    use std::collections::HashMap;
    let ip = |name: &str| serde_json::json!({"type":"remoteIpMatch","ipRefs":[{"name":name}]});
    let always = serde_json::json!({"type":"probability","ratio":1.0});
    let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"whole-view","namespace":"apps"},"spec":{
            "requestPlugins":[
                {"type":"RequestHeaderModifier","config":{"set":[]},"conditions":{"skip":{"allOf":[always]},"run":{"anyOf":[always,ip("entry")]}}},
                {"type":"RequestRestriction","config":{"mode":"Deny","conditions":{"allOf":[ip("deny")]}}},
                {"type":"RequestRestriction","config":{"mode":"Allow","conditions":{"allOf":[ip("optional")]}}},
                {"type":"RequestBodyBuffer","config":{},"body":{"conditions":{"run":{"allOf":[ip("body")]}}}}
            ],
            "responseHeaderPlugins":[{"type":"ResponseHeaderModifier","config":{"set":[]},"conditions":{"run":{"allOf":[ip("sync")]}}}],
            "responseBodyPlugins":[{"type":"BandwidthLimit","config":{"rate":"1mb"},"conditions":{"run":{"allOf":[ip("chunk")]}}}]
        }
    })).unwrap();
    let compiled = crate::plugins::http::compile_plugins(&owner);
    assert!(compiled.is_activatable, "{:?}", compiled.preparse_errors);
    let runtime = compiled.plugin_runtime.clone();
    assert_eq!(runtime.required_ip.len(), 5);
    let store = EdgionConfigDataStore::new();
    let mut resources = HashMap::new();
    for name in ["entry", "deny", "body", "sync", "chunk"] {
        let data = serde_json::from_value(serde_json::json!({"metadata":{"name":name,"namespace":"apps"},"spec":{"data":{"type":"IpList","config":{"items":[{"name":"main","cidrs":["192.0.2.0/24"]}]}}}})).unwrap();
        resources.insert(format!("apps/{name}"), Arc::new(data));
    }
    for missing in [
        None,
        Some("entry"),
        Some("deny"),
        Some("body"),
        Some("sync"),
        Some("chunk"),
        None,
    ] {
        let mut generation = resources.clone();
        if let Some(name) = missing {
            generation.remove(&format!("apps/{name}"));
        }
        store.full_set(&generation);
        let view = store.capture_snapshot();
        let mut session = MockPluginSession::new();
        session.expect_ensure_config_data_view().times(1).return_const(());
        session
            .expect_ip_list_matches()
            .withf(|_, ip| ip.is_none())
            .returning(move |key, ip| view.ip_list_matches(key, ip));
        session
            .expect_record_error()
            .with(mockall::predicate::eq(
                edgion_resources::EdgionErrorCode::IpListUnavailable(
                    edgion_resources::diagnostic::IpListUnavailable::Missing,
                ),
            ))
            .times(usize::from(missing.is_some()))
            .return_const(());
        assert_eq!(
            runtime.ip_dependencies_available(&mut session),
            missing.is_none(),
            "{missing:?}"
        );
        assert!(
            Arc::ptr_eq(&runtime, &compiled.plugin_runtime),
            "IpList-only changes retain the plugin runtime"
        );
    }
}

#[tokio::test]
async fn cold_reject_and_policy_block_precede_live_ip_dependency_attribution() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"priority","namespace":"apps"},"spec":{"requestPlugins":[{
            "type":"RequestHeaderModifier","config":{"set":[]},"conditions":{"run":{"allOf":[{"type":"remoteIpMatch","ipRefs":[{"name":"missing"}]}]}}
        }]}
    })).unwrap();
    for block in [false, true] {
        let mut runtime = PluginRuntime::new();
        assert!(runtime
            .add_resource_filters_with_cache(&owner, &mut EntryCache::default())
            .is_empty());
        runtime.invalid_plugins.record_non_retainable("OriginalStaticFailure");
        runtime.seal_fail_closed();
        if block {
            runtime.record_policy_action(
                "Mock",
                edgion_resources::resources::plugin_policy::PluginPolicyAction::Block { status: 451 },
            );
            runtime.seal_plugin_policy();
        }
        let mut session = MockPluginSession::new();
        session.expect_ensure_config_data_view().times(0);
        assert!(runtime.ip_dependencies_available(&mut session));
        let first = runtime.request_plugins_iter().next().unwrap();
        assert_eq!(
            first.name(),
            if block {
                "PluginPolicyBlock"
            } else {
                "RejectInvalidConfig"
            }
        );
        let mut log = PluginLog::new(first.name());
        let result = first.run_request(&mut session, &mut log).await;
        assert!(
            matches!(result, PluginRunningResult::ErrResponse { status, .. } if status == if block {451} else {500})
        );
    }
}

#[tokio::test]
async fn preflight_gate_checks_response_only_ip_dependency_before_cors_shortcut_and_recovers() {
    let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"only-response","namespace":"preflight-ip-gate"},"spec":{"responseHeaderPlugins":[{
            "type":"ResponseHeaderModifier","config":{"set":[]},"conditions":{"run":{"allOf":[{"type":"remoteIpMatch","ipRefs":[{"name":"net"}]}]}}
        }]}
    })).unwrap();
    let compiled = crate::plugins::http::compile_plugins(&owner);
    assert!(compiled.is_activatable, "{:?}", compiled.preparse_errors);
    let runtime = &compiled.plugin_runtime;
    assert!(runtime.request_plugins.is_empty());
    assert_eq!(runtime.required_ip.len(), 1);
    let store = crate::plugins::runtime::edgion_config_data::get_global_edgion_config_data_store();
    for ready in [false, true] {
        if ready {
            let data = serde_json::from_value(serde_json::json!({
                "metadata":{"name":"net","namespace":"preflight-ip-gate"},
                "spec":{"data":{"type":"IpList","config":{"items":[]}}}
            }))
            .unwrap();
            store.insert_raw_for_test("preflight-ip-gate/net", Arc::new(data));
        }
        let mut session = session_from_request(b"OPTIONS / HTTP/1.1\r\nHost: test\r\nOrigin: https://app.example\r\nAccess-Control-Request-Method: GET\r\n\r\n").await;
        let mut ctx = EdgionHttpContext::default();
        let mut early_session = session_from_request(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n").await;
        let early = runtime
            .run_early_request_ids(&mut early_session, &mut EdgionHttpContext::default())
            .await;
        assert_eq!(
            early,
            if ready {
                EarlyRequestIdOutcome::Continue
            } else {
                EarlyRequestIdOutcome::Terminated
            }
        );
        runtime.run_preflight_gate(&mut session, &mut ctx).await;
        assert_eq!(ctx.plugin_terminated(), !ready);
        assert_eq!(
            ctx.diagnostics
                .contains_error(edgion_resources::EdgionErrorCode::IpListUnavailable(
                    edgion_resources::diagnostic::IpListUnavailable::Missing
                )),
            !ready
        );
    }
}

#[tokio::test]
async fn empty_response_stage_runners_still_preflight_required_ip_view_before_headers() {
    let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"empty-response-gate","namespace":"b2-header-gate"},"spec":{"requestPlugins":[{
            "type":"RequestHeaderModifier","config":{"set":[]},"conditions":{"run":{"allOf":[{"type":"remoteIpMatch","ipRefs":[{"name":"never-published-b2-header-list"}]}]}}
        }]}
    })).unwrap();
    let compiled = crate::plugins::http::compile_plugins(&owner);
    assert!(compiled.is_activatable);
    assert_eq!(compiled.plugin_runtime.upstream_response_plugins_count(), 0);
    assert_eq!(compiled.plugin_runtime.upstream_response_async_plugins_count(), 0);
    for asynchronous in [false, true] {
        let (mut session, _client) = plugin_test_session().await;
        let mut ctx = EdgionHttpContext::default();
        let mut response = ResponseHeader::build(200, None).unwrap();
        if asynchronous {
            compiled
                .plugin_runtime
                .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut response)
                .await;
        } else {
            compiled
                .plugin_runtime
                .run_upstream_response_plugins_sync(&mut session, &mut ctx, &mut response);
        }
        assert!(ctx.plugin_terminated());
        assert_eq!(ctx.take_pending_response_local_reply().unwrap().0.status.as_u16(), 500);
        assert!(!ctx.response_write_started());
    }
}

#[test]
fn geo_required_inventory_precedes_outer_skip_and_content_only_recovery() {
    use crate::plugins::runtime::edgion_config_data::EdgionConfigDataStore;
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use edgion_common::conf_sync::traits::ConfHandler;
    let owner:edgion_resources::EdgionPlugins=serde_json::from_value(serde_json::json!({"metadata":{"name":"geo","namespace":"apps"},"spec":{"requestPlugins":[{"type":"GeoIpLocation","conditions":{"skip":{"allOf":[{"type":"probability","ratio":1.0}]}},"config":{"failOpen":true,"denyRuleGroups":[{"rules":[{"source":"DirectPeerIp","key":"country","values":["RU"]},{"source":"DirectPeerIp","key":"cidr","ipRefs":[{"name":"first"},{"name":"last"}]}]}]}}]}})).unwrap();
    let compiled = crate::plugins::http::compile_plugins(&owner);
    assert!(compiled.is_activatable, "{:?}", compiled.preparse_errors);
    let runtime = compiled.plugin_runtime.clone();
    assert_eq!(runtime.required_ip.len(), 1);
    let store = EdgionConfigDataStore::new();
    for ready in [false, true, false, true] {
        let mut resources = std::collections::HashMap::new();
        for name in if ready { vec!["first", "last"] } else { vec!["first"] } {
            let data=serde_json::from_value(serde_json::json!({"metadata":{"name":name,"namespace":"apps"},"spec":{"data":{"type":"IpList","config":{"items":[{"name":"main","cidrs":["0.0.0.0/0"]}]}}}})).unwrap();
            resources.insert(format!("apps/{name}"), Arc::new(data));
        }
        store.full_set(&resources);
        let view = store.capture_snapshot();
        let mut session = MockPluginSession::new();
        session.expect_ensure_config_data_view().times(1).return_const(());
        session
            .expect_ip_list_matches()
            .withf(|_, ip| ip.is_none())
            .returning(move |key, ip| view.ip_list_matches(key, ip));
        session
            .expect_record_error()
            .with(mockall::predicate::eq(
                edgion_resources::EdgionErrorCode::IpListUnavailable(
                    edgion_resources::diagnostic::IpListUnavailable::Missing,
                ),
            ))
            .times(usize::from(!ready))
            .return_const(());
        assert_eq!(runtime.ip_dependencies_available(&mut session), ready);
        assert!(Arc::ptr_eq(&runtime, &compiled.plugin_runtime));
    }
}

#[tokio::test]
async fn acl_published_legacy_generation_replaces_valid_and_clean_recovers() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    let authored = serde_json::json!({"metadata":{"name":"acl-generations","namespace":"apps"},"spec":{"requestPlugins":[{
        "type":"IpRestriction","config":{"allowRefs":[{"name":"networks"}],"status":403}
    }]}});
    let owner: edgion_resources::EdgionPlugins = serde_json::from_value(authored.clone()).unwrap();
    let mut cache = EntryCache::default();
    let mut valid = PluginRuntime::new();
    assert!(valid.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    valid.seal_fail_closed();
    let original = valid.request_plugins[0].clone();
    let mut retained = PluginRuntime::new();
    assert!(retained.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(Arc::ptr_eq(&original, &retained.request_plugins[0]));
    for (field, value) in [("allow", serde_json::Value::Null), ("deny", serde_json::json!([]))] {
        let mut input = authored.clone();
        input["spec"]["requestPlugins"][0]["config"][field] = value;
        let invalid: edgion_resources::EdgionPlugins = serde_json::from_value(input).unwrap();
        // Exercise the real conf-sync shape, not a deserialization error that
        // could leave an earlier admitted policy running.
        let transported: edgion_resources::EdgionPlugins =
            serde_json::from_str(&serde_json::to_string(&invalid).unwrap()).unwrap();
        let mut rejected = PluginRuntime::new();
        assert!(!rejected
            .add_resource_filters_with_cache(&transported, &mut cache)
            .is_empty());
        rejected.seal_fail_closed();
        let filter = rejected.request_plugins_iter().next().unwrap();
        assert_eq!(filter.name(), "RejectInvalidConfig");
        let mut session = MockPluginSession::new();
        session.expect_ensure_config_data_view().times(0);
        session.expect_ip_acl_decision().times(0);
        let mut log = PluginLog::new(filter.name());
        assert!(matches!(
            filter.run_request(&mut session, &mut log).await,
            PluginRunningResult::ErrResponse { status: 500, .. }
        ));
        let mut clean = PluginRuntime::new();
        assert!(clean.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
        clean.seal_fail_closed();
        assert_eq!(clean.request_plugins_iter().next().unwrap().name(), "IpRestriction");
        // Cache belongs to the original immutable source: invalid input must
        // not execute it, but the exact clean original may reuse its bundle.
        // Actual publisher source replacement has separate generation coverage.
        assert!(Arc::ptr_eq(&original, &clean.request_plugins[0]));
    }
}

#[tokio::test]
async fn acl_and_required_condition_share_actual_dispatch_adapter_snapshot() {
    use crate::plugins::runtime::conditions::ip_refs::IpConditionCompiler;
    use crate::plugins::runtime::edgion_config_data::get_global_edgion_config_data_store;
    use crate::plugins::runtime::session_adapter::PingoraSessionAdapter;
    use crate::plugins::runtime::traits::session::PluginSession;
    use edgion_resources::resources::edgion_plugins::AccessDecision;
    let name = "b5-dispatch-shared-networks";
    let store = get_global_edgion_config_data_store();
    let data = |cidr: &str| {
        Arc::new(serde_json::from_value(serde_json::json!({"metadata":{"name":name,"namespace":"apps"},"spec":{"data":{"type":"IpList","config":{"items":[{"name":"shared","cidrs":[cidr]}]}}}})).unwrap())
    };
    store.insert_raw_for_test(format!("apps/{name}"), data("192.0.2.0/24"));
    let owner:edgion_resources::EdgionPlugins=serde_json::from_value(serde_json::json!({"metadata":{"name":"shared-dispatch","namespace":"apps"},"spec":{"requestPlugins":[{
        "type":"IpRestriction","config":{"allowRefs":[{"name":name}]},"conditions":{"run":{"allOf":[{"type":"remoteIpMatch","ipRefs":[{"name":name}]}]}}
    }]}})).unwrap();
    let compiler = IpConditionCompiler::new(&owner).unwrap();
    let EdgionPlugin::IpRestriction(config) = &owner.spec.request_plugins.as_ref().unwrap()[0].plugin else {
        unreachable!()
    };
    let acl = compiler.bind_acl(&config.refs).unwrap();
    let mut runtime = PluginRuntime::new();
    assert!(runtime
        .add_resource_filters_with_cache(&owner, &mut EntryCache::default())
        .is_empty());
    assert_eq!(runtime.required_ip.len(), 1);
    let key = &runtime.required_ip[0];
    let ip = "192.0.2.1".parse().unwrap();
    let mut session = session_from_request(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n").await;
    let mut ctx = EdgionHttpContext::new();
    {
        let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
        assert!(runtime.ip_dependencies_available(&mut adapter));
        assert!(key.contains(&adapter, ip));
        // Content publication races after whole-runtime preflight. Later ACL
        // scalar access and nested filters on this adapter retain that view.
        store.insert_raw_for_test(format!("apps/{name}"), data("198.51.100.0/24"));
        adapter.ensure_config_data_view();
        assert!(key.contains(&adapter, ip));
        assert!(matches!(
            adapter.ip_acl_decision(&acl, Some(ip)).decision,
            AccessDecision::AllowByGroup(_)
        ));
    }
    let mut next = PingoraSessionAdapter::new(&mut session, &mut ctx);
    assert!(runtime.ip_dependencies_available(&mut next));
    assert!(!key.contains(&next, ip));
    assert!(matches!(
        next.ip_acl_decision(&acl, Some(ip)).decision,
        AccessDecision::DenyByWhitelistMiss
    ));
}

#[tokio::test]
#[cfg(feature = "wasm")]
async fn wasm_hook_modes_and_dsl_append_response_headers_in_stage_order() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::runtime::plugin_runtime::tests",
        "wasm_hook_modes_and_dsl_append_response_headers_in_stage_order",
        "EDGION_WASM_ORDER_TEST_CHILD",
        "wasm_hook_modes_and_dsl_append_response_headers_in_stage_order",
        || async {
            // Both entries use identical bytecode. A request invocation changes
            // this instance's marker from B to A before its response callback.
            let guest = wat::parse_str(
                r#"(module
                (import "env" "proxy_add_header_map_value"
                    (func $append (param i32 i32 i32 i32 i32) (result i32)))
                (memory (export "memory") 1)
                (data (i32.const 0) "x-orderAB")
                (global $marker (mut i32) (i32.const 8))
                (func (export "proxy_abi_version_0_2_1"))
                (func (export "proxy_on_request_headers") (param i32 i32 i32) (result i32)
                    (global.set $marker (i32.const 7)) (i32.const 0))
                (func (export "proxy_on_response_headers") (param i32 i32 i32) (result i32)
                    (drop (call $append (i32.const 2) (i32.const 0) (i32.const 7)
                        (global.get $marker) (i32.const 1)))
                    (i32.const 0)))"#,
            )
            .unwrap();
            use crate::plugins::http::wasm::vm_manager::artifacts::publish;
            use crate::plugins::runtime::edgion_config_data::create_edgion_config_data_handler;
            use base64::Engine as _;
            let store=create_edgion_config_data_handler();
            let artifact=serde_json::from_value(serde_json::json!({
                "metadata":{"name":"module","namespace":"apps","uid":"order"},
                "spec":{"data":{"type":"WasmArtifact","config":{"source":{"inline":base64::engine::general_purpose::STANDARD.encode(guest)}}}}
            })).unwrap();
            store.full_set(&std::collections::HashMap::from([("apps/module".into(),Arc::new(artifact))]));
            let wasm = |request_hooks| {
                serde_json::json!({"type":"Wasm","config":{
                    "artifactRefs":[{"name":"module"}],"requestHooks":request_hooks,"response":{"headers":true}
                }})
            };
            let resource: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
                "metadata":{"name":"wasm-order","namespace":"apps"},"spec":{
                    "requestPlugins":[wasm(true),wasm(false)],
                    "asyncResponsePlugins":[{"type":"Dsl","config":{"name":"last",
                        "source":"resp.append_header(\"x-order\", \"D\")"}}]
                }
            }))
            .unwrap();
            let compiled = crate::plugins::http::compile_plugins(&resource);
            assert!(compiled.is_activatable, "{:?}", compiled.preparse_errors);
            let runtime = &compiled.plugin_runtime;
            assert_eq!(runtime.deployments.len(),2);
            publish(&[], &runtime.deployments,&Default::default(),||{});
            tokio::time::timeout(std::time::Duration::from_secs(10),async {
                while runtime.deployments.iter().any(|d|d.select().is_none()) {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            let (mut session, _client) = plugin_test_session().await;
            let mut ctx = EdgionHttpContext::new();
            runtime.run_request_plugins(&mut session, &mut ctx).await;
            let mut response = ResponseHeader::build(200, None).unwrap();
            runtime
                .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut response)
                .await;
            let visible: Vec<_> = response
                .headers
                .get_all("x-order")
                .iter()
                .map(|value| value.to_str().unwrap())
                .collect();
            assert_eq!(visible, ["A", "B", "D"]);
            assert!(ctx.wasm.take().unwrap().finish());
            publish(&runtime.deployments,&[],&Default::default(),||{});
            store.full_set(&Default::default());
        },
    )
    .await;
}

#[tokio::test]
#[cfg(feature = "wasm")]
async fn wasm_attached_bundle_retains_body_metadata_and_skipped_companion_is_inert() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "wasm-attached", "namespace": "apps"},
        "spec": {"requestPlugins": [{"type": "Wasm",
            "conditions": {"skip": {"allOf": [{"type": "probability", "ratio": 1.0}]}},
            "config": {"artifactRefs":[{"name":"module"}],
                "response": {"body": true, "trailers": true}}
        }]}
    }))
    .unwrap();
    let mut cache = EntryCache::default();
    let mut first = PluginRuntime::new();
    assert!(first.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(first.has_unary_body_consumer());
    let mut retained = PluginRuntime::new();
    assert!(retained.add_resource_filters_with_cache(&owner, &mut cache).is_empty());
    assert!(retained.has_unary_body_consumer());
    assert_eq!(retained.upstream_response_async_plugins_count(), 1);
    assert!(Arc::ptr_eq(&first.request_plugins[0], &retained.request_plugins[0]));
    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(EdgionHttpContext::new());
    session.expect_install_wasm_binding().times(0);
    session.expect_wasm_binding().times(1).returning(|_| None);
    session.expect_install_attached_response_processor().times(0);
    let mut log = PluginLog::new("Wasm");
    assert_eq!(
        retained.request_plugins[0].run_request(&mut session, &mut log).await,
        PluginRunningResult::Nothing
    );
    assert_eq!(
        retained
            .upstream_response_async_plugins_iter()
            .next()
            .unwrap()
            .run_upstream_response(&mut session, &mut log)
            .await,
        PluginRunningResult::GoodNext
    );
}

struct CookieCleanupContinuationWitness;

#[async_trait]
impl RequestFilter for CookieCleanupContinuationWitness {
    fn name(&self) -> &str {
        "CookieCleanupContinuationWitness"
    }
    async fn run_request(&self, _session: &mut dyn PluginSession, _log: &mut PluginLog) -> PluginRunningResult {
        panic!("a Cookie cleanup rejection must stop the plugin chain");
    }
}

#[tokio::test]
async fn cookie_cleanup_errors_stop_runtime_and_use_canonical_http_grpc_replies() {
    use crate::plugins::http::key_auth::KeyAuth;
    use edgion_resources::common::KeyGet;
    use edgion_resources::resources::edgion_plugins::plugin_configs::KeyMetadata;
    use tokio::io::AsyncReadExt;
    for grpc in [false, true] {
        for status in [400, 500] {
            let (mut session, mut client) = plugin_test_session().await;
            session
                .req_header_mut()
                .append_header("cookie", "token=accepted-cookie-key")
                .unwrap();
            session
                .req_header_mut()
                .append_header("cookie", http::HeaderValue::from_bytes(b"opaque=\xff").unwrap())
                .unwrap();
            let original = session.req_header().headers.clone();
            let mut ctx = EdgionHttpContext::default();
            ctx.request_info.is_grpc_request = grpc;
            let mut runtime = PluginRuntime::new();
            if status == 400 {
                let config = KeyAuthConfig {
                    key_sources: vec![KeyGet::Cookie { name: "token".into() }],
                    hide_credentials: true,
                    resolved_keys: Some(std::collections::HashMap::from([(
                        "accepted-cookie-key".into(),
                        KeyMetadata {
                            headers: Default::default(),
                            group: "test".into(),
                        },
                    )])),
                    ..Default::default()
                };
                runtime.add_request_filter(KeyAuth::create(&config));
            } else {
                // Actual auth-plugin propagation of Internal is tested in each
                // auth suite; here exercise its real shared runtime response.
                runtime.add_request_filter(Box::new(FixedResultFilter(
                    crate::plugins::http::common::auth_common::cookie_cleanup_failure(
                        crate::request_cookie::CookieEditError::Internal,
                    ),
                )));
            }
            runtime.add_request_filter(Box::new(CookieCleanupContinuationWitness));
            runtime.run_request_plugins(&mut session, &mut ctx).await;
            assert!(ctx.plugin_terminated());
            assert_eq!(ctx.final_downstream_status(), Some(if grpc { 200 } else { status }));
            assert_eq!(
                session
                    .req_header()
                    .headers
                    .get_all("cookie")
                    .iter()
                    .collect::<Vec<_>>(),
                original.get_all("cookie").iter().collect::<Vec<_>>()
            );
            let wire = tokio::time::timeout(Duration::from_secs(1), async {
                let mut wire = Vec::new();
                while !wire.windows(4).any(|part| part == b"\r\n\r\n") {
                    let mut chunk = [0u8; 1024];
                    let count = client.read(&mut chunk).await.unwrap();
                    assert_ne!(count, 0);
                    wire.extend_from_slice(&chunk[..count]);
                    assert!(wire.len() <= 8192);
                }
                wire
            })
            .await
            .unwrap();
            let text = String::from_utf8(wire).unwrap().to_ascii_lowercase();
            assert!(text.starts_with(&format!("http/1.1 {} ", if grpc { 200 } else { status })));
            if grpc {
                let code = http_to_grpc_status(status).0;
                assert_eq!(ctx.request_info.grpc_status(), Some(code));
                assert!(text.contains(&format!("grpc-status: {code}")));
            }
            assert!(!text.contains("accepted-cookie-key"));
            assert!(!text.contains("opaque"));
        }
    }
}

#[tokio::test]
async fn upstream_priority_is_shared_across_global_gateway_and_route_runtimes() {
    use crate::plugins::http::compile_plugins;
    use crate::UpstreamJumpTarget;

    fn runtime(scope: &str, key: &str, priority: u16) -> Arc<PluginRuntime> {
        let owner: EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "default", "name": scope},
            "spec": {"requestPlugins": [{
                "type": "DynamicExternalUpstream",
                "dye": {"request": [{"name": "X-Selection"}]},
                "config": {
                    "upstreamPriority": priority,
                    "from": {"type": "header", "name": key},
                    "onMissing": "reject",
                    "domainMap": {"test": {"domain": format!("{scope}.example"), "port": 80, "tls": false}}
                }
            }]}
        }))
        .unwrap();
        let compiled = compile_plugins(&owner);
        assert!(compiled.is_activatable, "{:?}", compiled.preparse_errors);
        Arc::clone(&compiled.plugin_runtime)
    }

    let global = runtime("global", "host", 0);
    // Running this resolver instead of skipping the tie would reject the request.
    let gateway = runtime("gateway", "x-missing", 0);
    for (priority, expected) in [(0, "global.example"), (1, "route.example")] {
        let route = runtime("route", "host", priority);
        let (mut session, _client) = plugin_test_session().await;
        let mut ctx = EdgionHttpContext::new();
        for layer in [&global, &gateway] {
            layer.run_request_plugins_after_early_ids(&mut session, &mut ctx).await;
            assert!(!ctx.plugin_terminated());
            assert!(
                matches!(ctx.jump_target(), Some(UpstreamJumpTarget::External(target)) if target.domain == "global.example")
            );
        }
        route.run_request_plugins(&mut session, &mut ctx).await;
        assert!(!ctx.plugin_terminated());
        assert!(matches!(ctx.jump_target(), Some(UpstreamJumpTarget::External(target)) if target.domain == expected));
        assert!(!session.req_header().headers.contains_key("x-selection"));
        PingoraSessionAdapter::new(&mut session, &mut ctx)
            .commit_upstream_selection()
            .unwrap();
        assert_eq!(session.req_header().headers["x-selection"], format!("{expected}:80"));
    }
}

#[tokio::test]
async fn region_route_unavailable_policy_survives_compilation_and_real_dispatch() {
    use crate::plugins::http::compile_plugins;
    for unavailable in ["missing", "modulo", "denied"] {
        for fail_open in [true, false] {
            for gate in ["enabled", "disabled", "condition"] {
                let mut entry = serde_json::json!({"type":"RegionRoute","config":{
                    "clusterRegionRef":{"name":"missing-dispatch-setting"},
                    "failOpen":fail_open,"statusOnError":500,
                    "hashCalc":{"modulo":1000,"writeBack":[{"type":"header","name":"X-Hash"}]},
                    "routeRules":[{"type":"RouteByHashRange"}],
                    "keyGet":[{"type":"header","name":"Host"}]
                }});
                if unavailable == "modulo" {
                    entry["config"]["hashCalc"]["modulo"] = 1.into();
                }
                if unavailable == "denied" {
                    entry["config"]["clusterRegionRef"]["refDenied"] =
                        serde_json::json!({"targetNamespace":"default","targetName":"missing-dispatch-setting"});
                }
                if gate == "disabled" {
                    entry["enable"] = false.into();
                }
                if gate == "condition" {
                    entry["conditions"] = serde_json::json!({"skip":{"allOf":[
                        {"type":"keyExist","key":{"type":"header","name":"host"}}
                    ]}});
                }
                let resource: EdgionPlugins = serde_json::from_value(serde_json::json!({
                    "metadata":{"name":"policy-dispatch","namespace":"default"},
                    "spec":{"requestPlugins":[entry,{"type":"CtxSet","config":{"vars":[
                        {"name":"continued","value":"yes"}
                    ]}}]}
                }))
                .unwrap();
                let compiled = compile_plugins(&resource);
                let mut schema_errors = resource.validate_plugins();
                let mut runtime_errors = compiled.preparse_errors.clone();
                schema_errors.sort();
                runtime_errors.sort();
                assert_eq!(schema_errors, runtime_errors, "{unavailable}/{gate}");
                assert!(compiled.is_activatable);
                let (mut session, _client) = plugin_test_session().await;
                let original_headers = session.req_header().headers.clone();
                let mut ctx = EdgionHttpContext::new();
                compiled
                    .plugin_runtime
                    .run_request_plugins(&mut session, &mut ctx)
                    .await;
                let rejects = !fail_open && gate == "enabled";
                assert_eq!(ctx.plugin_terminated(), rejects, "{unavailable}/{gate}");
                assert_eq!(ctx.get_ctx_var("continued"), if rejects { None } else { Some("yes") });
                assert_eq!(session.req_header().headers, original_headers);
                assert_eq!(ctx.final_downstream_status(), if rejects { Some(500) } else { None });
            }
        }
    }
}

#[cfg(not(feature = "wasm"))]
#[test]
fn compiled_out_wasm_request_and_attached_entries_fail_closed() {
    for config in [
        serde_json::json!({"artifactRefs":[{"name":"module"}]}),
        serde_json::json!({"artifactRefs":[{"name":"module"}], "response": {"body": true}}),
        serde_json::json!({"artifactRefs":[{"name":"module"}], "requestHooks": false, "response": {"body": true}}),
    ] {
        let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "wasm-off", "namespace": "apps"},
            "spec": {"requestPlugins": [{"type": "Wasm", "config": config}]}
        }))
        .unwrap();
        let mut runtime = PluginRuntime::new();
        let errors = runtime.add_resource_filters_with_cache(&owner, &mut EntryCache::default());
        assert!(errors.iter().any(|error| error.contains("(Wasm)")), "{errors:?}");
        assert_eq!(runtime.request_plugins_iter().count(), 0);
        assert_eq!(runtime.upstream_response_async_plugins_count(), 0);
        assert!(!runtime.invalid_plugins.is_empty());
    }
}
