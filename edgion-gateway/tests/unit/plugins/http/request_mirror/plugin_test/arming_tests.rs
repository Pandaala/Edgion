#![allow(clippy::field_reassign_with_default)]

use super::*;
use crate::backends::get_roundrobin_store;
use crate::plugins::http::common::http_client::get_mirror_http_client;
use crate::plugins::runtime::session_adapter::{record_outcome_tests, PingoraSessionAdapter};
use crate::plugins::runtime::traits::session::MockPluginSession;
use crate::plugins::runtime::traits::test_helpers::setup_header_mocks;
use crate::EdgionHttpContext;
use edgion_resources::constants::labels::k8s::SERVICE_NAME;
use edgion_resources::resources::http_route::BackendObjectReference;
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointConditions, EndpointPort, EndpointSlice};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use pingora_core::protocols::http::RequestBodyBuffer;
use std::collections::{BTreeMap, HashMap};

const TEST_NS: &str = "mirror-arming-test";
const TEST_SERVICE: &str = "mirror-arming-backend";
// TEST-NET-1 is only endpoint-selection data. The test writer has no transport.
const TEST_ADDR: &str = "192.0.2.10";
const TEST_PORT: i32 = 8080;

pub(super) enum WriterEvent {
    Prepared {
        method: reqwest::Method,
        url: String,
        headers: HeaderMap,
        snapshot: Option<Bytes>,
    },
    Chunk(Bytes),
    Finished {
        status: &'static str,
        bytes: u64,
        chunks: u64,
    },
}

pub(super) async fn consume_without_network(
    events: &mpsc::UnboundedSender<WriterEvent>,
    method: reqwest::Method,
    url: String,
    headers: HeaderMap,
    uses_snapshot: bool,
    stream: impl tokio_stream::Stream<Item = Result<Bytes, std::io::Error>>,
) -> Result<(), reqwest::Error> {
    tokio::pin!(stream);
    let snapshot = if uses_snapshot {
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            data.extend_from_slice(&chunk.unwrap());
        }
        Some(Bytes::from(data))
    } else {
        None
    };
    events
        .send(WriterEvent::Prepared {
            method,
            url,
            headers,
            snapshot,
        })
        .unwrap();
    if !uses_snapshot {
        while let Some(chunk) = stream.next().await {
            events.send(WriterEvent::Chunk(chunk.unwrap())).unwrap();
        }
    }
    Ok(())
}

fn observe_writer(plugin: &mut RequestMirrorPlugin) -> mpsc::UnboundedReceiver<WriterEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    Arc::get_mut(&mut plugin.dispatch).unwrap().writer_events = Some(tx);
    rx
}

/// Exercise both the real filter registration and the post-filter dispatch.
pub(super) async fn run_admitted(
    plugin: &RequestMirrorPlugin,
    session: &mut dyn PluginSession,
    log: &mut PluginLog,
) -> PluginRunningResult {
    let mut original = record_outcome_tests::test_session().await;
    let mut ctx = EdgionHttpContext::new();
    let mut adapter = PingoraSessionAdapter::new(&mut original, &mut ctx);
    let result = plugin.run_request(&mut adapter, log).await;
    assert!(log.render_for_test().is_empty());
    ctx.finish_plugin_stage("request_filters", vec![std::mem::replace(log, PluginLog::disabled())]);
    let mut pending = ctx.take_pending_mirrors().unwrap();
    assert_eq!(pending.len(), 1);
    assert!(ctx.take_pending_mirrors().is_none());
    PendingMirror::dispatch_all(&mut pending, session).await;
    PendingMirror::finish_logs(&pending, ctx.stage_logs_mut());
    *log = ctx.stage_logs_mut()[0].filters.pop().unwrap();
    result
}

async fn next_event(events: &mut mpsc::UnboundedReceiver<WriterEvent>) -> WriterEvent {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn assert_prepared(
    events: &mut mpsc::UnboundedReceiver<WriterEvent>,
    snapshot: Option<Bytes>,
    query_suffix: &str,
) {
    let WriterEvent::Prepared {
        method,
        url,
        headers,
        snapshot: actual,
    } = next_event(events).await
    else {
        panic!("expected prepared mirror request");
    };
    assert_eq!(method, reqwest::Method::POST);
    assert_eq!(url, format!("http://{TEST_ADDR}:{TEST_PORT}/mirror{query_suffix}"));
    assert_eq!(headers["host"], format!("{TEST_ADDR}:{TEST_PORT}"));
    assert_eq!(headers["x-mirror"], "true");
    assert_eq!(actual, snapshot);
    if snapshot.is_some() {
        assert!(!headers.contains_key("content-length"));
        assert!(!headers.contains_key("transfer-encoding"));
    }
}

async fn assert_finished(
    events: &mut mpsc::UnboundedReceiver<WriterEvent>,
    plugin: &RequestMirrorPlugin,
    expected: (&str, u64, u64),
) {
    let WriterEvent::Finished { status, bytes, chunks } = next_event(events).await else {
        panic!("expected completed mirror writer");
    };
    assert_eq!((status, bytes, chunks), expected);
    assert_eq!(
        plugin.dispatch.semaphore.available_permits(),
        plugin.dispatch.tuning.max_concurrent
    );
    assert!(events.try_recv().is_err());
}

/// Publish the shared immutable fixture once: concurrent replacements of
/// the same service can transiently invalidate endpoint selection.
fn insert_test_endpoint_slice() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(publish_test_endpoint_slice);
}

fn publish_test_endpoint_slice() {
    let mut labels = BTreeMap::new();
    labels.insert(SERVICE_NAME.to_string(), TEST_SERVICE.to_string());
    let slice = EndpointSlice {
        metadata: ObjectMeta {
            name: Some(format!("{TEST_SERVICE}-slice")),
            namespace: Some(TEST_NS.to_string()),
            labels: Some(labels),
            ..Default::default()
        },
        address_type: "IPv4".to_string(),
        endpoints: vec![Endpoint {
            addresses: vec![TEST_ADDR.to_string()],
            conditions: Some(EndpointConditions {
                ready: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }],
        ports: Some(vec![EndpointPort {
            port: Some(TEST_PORT),
            ..Default::default()
        }]),
    };
    let mut add = HashMap::new();
    add.insert(format!("{TEST_NS}/{TEST_SERVICE}-slice"), slice);
    get_roundrobin_store().update_data_only(add, HashMap::new(), &Default::default());
}

fn test_plugin_with_tuning(mut tuning: MirrorTuning) -> RequestMirrorPlugin {
    // The mirror access log needs process-wide log infrastructure that a
    // unit test does not bootstrap.
    tuning.mirror_log = false;
    owned_plugin(
        HTTPRequestMirrorFilter {
            backend_ref: BackendObjectReference {
                group: Some(String::new()),
                kind: None,
                name: TEST_SERVICE.to_string(),
                namespace: Some(TEST_NS.to_string()),
                port: Some(TEST_PORT),
                ref_denied: None,
            },
            fraction: None,
            percent: None,
        },
        tuning,
    )
}

fn owned_plugin(config: HTTPRequestMirrorFilter, tuning: MirrorTuning) -> RequestMirrorPlugin {
    let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({"metadata":{"name":"mirror-owner","namespace":TEST_NS},"spec":{"rules":[{"filters":[{"type":"RequestMirror","requestMirror":config}]}]}})).unwrap();
    let field = edgion_resources::resources::refs::route_fields::HttpRouteMirrorRefs::from_route(&route)
        .unwrap()
        .effective_at(0, None, 0)
        .unwrap();
    RequestMirrorPlugin::new(field, tuning).unwrap()
}

fn test_plugin() -> RequestMirrorPlugin {
    test_plugin_with_tuning(MirrorTuning::default())
}

#[test]
fn different_plugin_generations_share_the_process_mirror_client() {
    let before = get_mirror_http_client();

    let mut first_tuning = MirrorTuning::default();
    first_tuning.connect_timeout_ms = 11;
    first_tuning.write_timeout_ms = 17;
    let _first = test_plugin_with_tuning(first_tuning);
    let after_first = get_mirror_http_client();

    let mut second_tuning = MirrorTuning::default();
    second_tuning.connect_timeout_ms = 23;
    second_tuning.write_timeout_ms = 29;
    let _second = test_plugin_with_tuning(second_tuning);
    let after_second = get_mirror_http_client();

    assert!(std::ptr::eq(before, after_first));
    assert!(std::ptr::eq(before, after_second));
}

#[test]
fn mirror_omits_owned_certificate_names_even_after_later_writes() {
    let mut ctx = EdgionHttpContext::new();
    assert!(ctx.seal_certificate_header(HeaderName::from_static("x-client-cert"), &HeaderMap::new()));
    let session = test_session_with_context(
        Some(true),
        ctx,
        &[("X-Client-Cert", "unexpected"), ("X-Other", "keep")],
        None,
    );
    let headers = test_plugin().dispatch.build_headers(&session, "backend");
    assert!(!headers.contains_key("x-client-cert"));
    assert_eq!(headers["x-other"], "keep");
}

fn test_session(headers_end_stream: Option<bool>) -> MockPluginSession {
    test_session_with_context(headers_end_stream, EdgionHttpContext::new(), &[], None)
}

fn test_session_with_context(
    headers_end_stream: Option<bool>,
    ctx: EdgionHttpContext,
    headers: &[(&str, &str)],
    query: Option<&'static str>,
) -> MockPluginSession {
    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(ctx);
    session
        .expect_request_headers_end_stream()
        .return_const(headers_end_stream);
    session.expect_declares_body().never();
    session.expect_get_wire_path().return_const("/mirror".to_string());
    session.expect_request_query().return_const(query);
    session.expect_get_method().return_const("POST".to_string());
    setup_header_mocks(&mut session, headers);
    session
}

#[tokio::test]
async fn disabled_sampling_and_saturated_concurrency_do_not_start_writer() {
    for disabled in [true, false] {
        let mut plugin = test_plugin();
        let mut events = observe_writer(&mut plugin);
        let held = if disabled {
            plugin.config.percent = Some(0);
            None
        } else {
            Some(
                plugin
                    .dispatch
                    .semaphore
                    .clone()
                    .try_acquire_many_owned(plugin.dispatch.tuning.max_concurrent as u32)
                    .unwrap(),
            )
        };
        // No post-filter session access is allowed before concurrency admission.
        let mut session = MockPluginSession::new();
        let mut log = PluginLog::new("RequestMirror");
        assert_eq!(
            if disabled {
                plugin.run_request(&mut session, &mut log).await
            } else {
                run_admitted(&plugin, &mut session, &mut log).await
            },
            PluginRunningResult::GoodNext
        );
        assert_eq!(
            log.render_for_test(),
            if disabled {
                "mirror disabled"
            } else {
                "mirror skipped concurrency"
            }
        );
        assert!(events.try_recv().is_err());
        drop(held);
        assert_eq!(
            plugin.dispatch.semaphore.available_permits(),
            plugin.dispatch.tuning.max_concurrent
        );
    }
}

#[tokio::test]
async fn denied_or_wrong_kind_mirror_never_arms_or_uses_session() {
    for (denied, group, kind, diagnostic) in [
        (true, "", "Service", "mirror ref denied"),
        (false, "example.com", "Service", "mirror invalid kind"),
        (false, "", "Secret", "mirror invalid kind"),
    ] {
        let mut config = test_plugin().config;
        config.backend_ref.group = Some(group.to_string());
        config.backend_ref.kind = Some(kind.to_string());
        config.backend_ref.ref_denied = denied.then(|| edgion_resources::resources::common::RefDenied {
            target_namespace: TEST_NS.to_string(),
            target_name: TEST_SERVICE.to_string(),
            reason: None,
        });
        let mut plugin = owned_plugin(config, MirrorTuning::default());
        let mut events = observe_writer(&mut plugin);
        // No session expectation is installed: even reading the request
        // context or preparing its body before rejecting fails this test.
        let mut session = MockPluginSession::new();
        let mut log = PluginLog::new("RequestMirror");
        assert_eq!(
            plugin.run_request(&mut session, &mut log).await,
            PluginRunningResult::GoodNext
        );
        assert!(log.render_for_test().contains(diagnostic));
        assert!(events.try_recv().is_err());
        assert_eq!(
            plugin.dispatch.semaphore.available_permits(),
            plugin.dispatch.tuning.max_concurrent
        );
    }
}

#[tokio::test]
async fn later_rejection_drops_bodyless_and_committed_mirrors_without_a_writer() {
    insert_test_endpoint_slice();
    for cached in [false, true] {
        let mut plugin = test_plugin();
        let mut events = observe_writer(&mut plugin);
        let mut session = record_outcome_tests::test_session().await;
        let mut ctx = EdgionHttpContext::new();
        let (mut storage, view) = crate::request_body::BodyStorage::new(1024, 1024);
        if cached {
            storage.write(&Bytes::from_static(b"committed")).await.unwrap();
            storage.finish().await.unwrap();
            ctx.request_body.install(view);
        }
        let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
        let mut log = PluginLog::new("RequestMirror");
        assert_eq!(
            plugin.run_request(&mut adapter, &mut log).await,
            PluginRunningResult::GoodNext
        );
        assert_eq!(Arc::strong_count(&plugin.dispatch), 2);
        assert_eq!(
            plugin.dispatch.semaphore.available_permits(),
            plugin.dispatch.tuning.max_concurrent
        );
        assert!(log.render_for_test().is_empty());
        adapter.set_terminate();
        assert!(ctx.plugin_terminated());
        assert!(ctx.take_pending_mirrors().is_none());
        assert!(!ctx.has_mirror_state());
        assert_eq!(Arc::strong_count(&plugin.dispatch), 1);
        drop(plugin);
        assert!(events.recv().await.is_none());
    }
}

#[tokio::test]
async fn deferred_mirror_reads_final_request_and_keeps_nested_log_ownership() {
    insert_test_endpoint_slice();
    let mut plugin = test_plugin();
    let mut events = observe_writer(&mut plugin);
    let mut session = record_outcome_tests::test_session().await;
    let mut ctx = EdgionHttpContext::new();
    ctx.request_query.capture(None).unwrap();
    let (mut storage, view) = crate::request_body::BodyStorage::new(1024, 1024);
    storage.write(&Bytes::from_static(b"original")).await.unwrap();
    storage.finish().await.unwrap();
    ctx.request_body.install(view.clone());
    let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
    adapter.set_request_header("x-consumer-username", "client").unwrap();
    adapter.set_request_header("authorization", "test").unwrap();
    let mut nested = PluginLog::with_alias("RequestMirror", Some("early"));
    assert_eq!(
        plugin.run_request(&mut adapter, &mut nested).await,
        PluginRunningResult::GoodNext
    );
    let mut saturated = test_plugin_with_tuning(MirrorTuning {
        max_concurrent: 1,
        ..Default::default()
    });
    let mut skipped_events = observe_writer(&mut saturated);
    let _held = saturated.dispatch.semaphore.try_acquire().unwrap();
    let mut native = PluginLog::new("RequestMirror");
    assert_eq!(
        saturated.run_request(&mut adapter, &mut native).await,
        PluginRunningResult::GoodNext
    );
    adapter
        .set_request_header("x-consumer-username", "authenticated")
        .unwrap();
    adapter.remove_request_header("authorization").unwrap();
    adapter.set_upstream_uri("/final").unwrap();
    adapter.set_request_query("keep=1").unwrap();
    view.overwrite_body(Bytes::from_static(b"filtered")).unwrap();
    let index = ctx.start_pending_edgion_plugins_log("test".into());
    ctx.pending_edgion_plugins_log_mut(index).unwrap().logs.push(nested);
    ctx.finish_plugin_stage("request_filters", vec![native]);
    let mut pending = ctx.take_pending_mirrors().unwrap();
    assert_eq!(pending.len(), 2);
    let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
    PendingMirror::dispatch_all(&mut pending, &mut adapter).await;
    PendingMirror::finish_logs(&pending, ctx.stage_logs_mut());
    assert!(ctx.take_pending_mirrors().is_none());
    let stage = &ctx.stage_logs()[0];
    assert_eq!(stage.filters[0].render_for_test(), "mirror skipped concurrency");
    assert_eq!(stage.edgion_plugins[0].logs[0].render_for_test(), "mirror sent");
    assert!(skipped_events.try_recv().is_err());
    let WriterEvent::Prepared {
        url, headers, snapshot, ..
    } = next_event(&mut events).await
    else {
        panic!("expected a prepared snapshot");
    };
    assert_eq!(url, format!("http://{TEST_ADDR}:{TEST_PORT}/final?keep=1"));
    assert_eq!(headers["x-consumer-username"], "authenticated");
    assert!(!headers.contains_key("authorization"));
    assert_eq!(snapshot.unwrap(), "filtered");
    assert_finished(&mut events, &plugin, ("ok", 8, 1)).await;
}

#[tokio::test]
async fn ai_mirror_waits_for_admission_and_never_reads_provider_rewrites() {
    insert_test_endpoint_slice();
    for admitted in [false, true] {
        let mut plugin = test_plugin();
        let mut events = observe_writer(&mut plugin);
        let mut session = record_outcome_tests::test_session().await;
        let mut ctx = EdgionHttpContext::new();
        ctx.request_query.capture(None).unwrap();
        let (mut storage, view) = crate::request_body::BodyStorage::new(1024, 1024);
        storage.write(&Bytes::from_static(b"client")).await.unwrap();
        storage.finish().await.unwrap();
        ctx.request_body.install(view.clone());
        let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
        let mut log = PluginLog::new("RequestMirror");
        plugin.run_request(&mut adapter, &mut log).await;
        adapter.set_upstream_uri("/client").unwrap();
        let pending = ctx.take_pending_mirrors().unwrap();
        let mut adapter = PingoraSessionAdapter::new(&mut session, &mut ctx);
        let captured = AiMirrors::capture(pending, &mut adapter).await;
        adapter.set_request_header("authorization", "provider").unwrap();
        adapter.set_request_header("x-api-key", "provider").unwrap();
        adapter.set_upstream_uri("/provider").unwrap();
        adapter.set_request_query("provider=1").unwrap();
        view.overwrite_body(Bytes::from_static(b"converted")).unwrap();
        assert!(events.try_recv().is_err());
        if !admitted {
            drop(captured);
            assert_eq!(
                plugin.dispatch.semaphore.available_permits(),
                plugin.dispatch.tuning.max_concurrent
            );
            drop(plugin);
            assert!(events.recv().await.is_none());
            continue;
        }
        captured.dispatch(&mut adapter);
        let WriterEvent::Prepared {
            url, headers, snapshot, ..
        } = next_event(&mut events).await
        else {
            panic!("expected a client snapshot");
        };
        assert_eq!(url, format!("http://{TEST_ADDR}:{TEST_PORT}/client"));
        assert!(!headers.contains_key("authorization"));
        assert!(!headers.contains_key("x-api-key"));
        assert_eq!(snapshot.unwrap(), "client");
        assert_finished(&mut events, &plugin, ("ok", 6, 1)).await;
    }
}

#[tokio::test]
async fn committed_snapshot_has_independent_body_and_framing() {
    insert_test_endpoint_slice();
    let mut plugin = test_plugin();
    let mut events = observe_writer(&mut plugin);
    let (mut storage, view) = crate::request_body::BodyStorage::new(1024, 1024);
    storage.write(&Bytes::from_static(b"original")).await.unwrap();
    storage.finish().await.unwrap();
    view.overwrite_body(Bytes::from_static(b"committed")).unwrap();
    let mut ctx = EdgionHttpContext::new();
    ctx.request_body.install(view.clone());
    let mut session = test_session_with_context(
        Some(false),
        ctx,
        &[("content-length", "8"), ("transfer-encoding", "chunked")],
        None,
    );
    let snapshot = view.snapshot_reader().unwrap();
    session
        .expect_request_body_snapshot_reader()
        .withf(|original| !*original)
        .times(1)
        .return_once(move |_| Ok(snapshot));
    session.expect_set_mirror_state().never();
    let mut log = PluginLog::new("RequestMirror");

    assert_eq!(
        run_admitted(&plugin, &mut session, &mut log).await,
        PluginRunningResult::GoodNext
    );
    assert_eq!(log.render_for_test(), "mirror sent");
    view.overwrite_body(Bytes::from_static(b"later")).unwrap();
    assert_prepared(&mut events, Some(Bytes::from_static(b"committed")), "").await;
    assert_finished(&mut events, &plugin, ("ok", 9, 1)).await;
    assert_eq!(view.read_all().await.unwrap(), "later");
}

#[tokio::test]
async fn headers_end_stream_does_not_install_armed_streaming_state() {
    insert_test_endpoint_slice();
    for (query, query_suffix) in [
        (None, ""),
        (Some(""), "?"),
        (
            Some("key=one&key=two&encoded=a%20b%26c"),
            "?key=one&key=two&encoded=a%20b%26c",
        ),
    ] {
        let mut plugin = test_plugin();
        let mut events = observe_writer(&mut plugin);
        let mut session = test_session_with_context(Some(true), EdgionHttpContext::new(), &[], query);
        // A transport-level header END_STREAM proves the empty body complete,
        // so no armed mirror state is installed.
        session.expect_set_mirror_state().never();
        let mut log = PluginLog::new("RequestMirror");

        let result = run_admitted(&plugin, &mut session, &mut log).await;

        assert_eq!(result, PluginRunningResult::GoodNext);
        assert_eq!(log.render_for_test(), "mirror sent");
        assert_prepared(&mut events, None, query_suffix).await;
        assert_finished(&mut events, &plugin, ("ok", 0, 0)).await;
    }
}

#[tokio::test]
async fn headers_without_end_stream_keep_armed_streaming_state() {
    insert_test_endpoint_slice();
    let mut plugin = test_plugin();
    let mut events = observe_writer(&mut plugin);
    let mut session = test_session(Some(false));
    // This is the H2 `Content-Length: 0` without END_STREAM shape: header
    // declarations cannot replace the transport fact. It also proves the
    // fixture resolves a real mirror target; otherwise the positive test
    // above could pass because of an early mirror-resolution return.
    let (state_tx, state_rx) = oneshot::channel();
    session.expect_set_mirror_state().times(1).return_once(|state| {
        assert!(matches!(state, MirrorState::Streaming { .. }));
        assert!(state_tx.send(state).is_ok());
        true
    });
    let mut log = PluginLog::new("RequestMirror");

    let result = run_admitted(&plugin, &mut session, &mut log).await;

    assert_eq!(result, PluginRunningResult::GoodNext);
    assert_eq!(log.render_for_test(), "mirror sent");
    assert_prepared(&mut events, None, "").await;
    assert_eq!(
        plugin.dispatch.semaphore.available_permits(),
        plugin.dispatch.tuning.max_concurrent - 1
    );
    let MirrorState::Streaming {
        body_tx,
        writer_handle,
        cancellation,
        ..
    } = state_rx.await.unwrap()
    else {
        panic!("expected streaming mirror");
    };
    body_tx.send(Ok(Bytes::from_static(b"streamed body"))).await.unwrap();
    let WriterEvent::Chunk(body) = next_event(&mut events).await else {
        panic!("expected streamed body chunk");
    };
    assert_eq!(body, "streamed body");
    cancellation.complete();
    drop(body_tx);
    writer_handle.await.unwrap();
    assert_finished(&mut events, &plugin, ("ok", 13, 1)).await;
}

#[tokio::test]
async fn unknown_headers_end_stream_keeps_armed_streaming_state() {
    insert_test_endpoint_slice();
    let mut plugin = test_plugin();
    let mut events = observe_writer(&mut plugin);
    let mut session = test_session(None);
    // `None` means the session cannot provide the transport fact: stay
    // conservative.
    let (state_tx, state_rx) = oneshot::channel();
    session.expect_set_mirror_state().times(1).return_once(|state| {
        assert!(matches!(state, MirrorState::Streaming { .. }));
        assert!(state_tx.send(state).is_ok());
        true
    });
    let mut log = PluginLog::new("RequestMirror");

    let result = run_admitted(&plugin, &mut session, &mut log).await;

    assert_eq!(result, PluginRunningResult::GoodNext);
    assert_eq!(log.render_for_test(), "mirror sent");
    assert_prepared(&mut events, None, "").await;
    drop(state_rx.await.unwrap());
    assert_finished(&mut events, &plugin, ("body_abandoned", 0, 0)).await;
}

#[tokio::test]
async fn frozen_body_stage_refuses_streaming_mirror_install() {
    insert_test_endpoint_slice();
    let mut plugin = test_plugin();
    let mut events = observe_writer(&mut plugin);
    let mut session = test_session(Some(false));
    session.expect_set_mirror_state().times(1).return_once(|state| {
        assert!(matches!(state, MirrorState::Streaming { .. }));
        false
    });
    let mut log = PluginLog::new("RequestMirror");

    let result = run_admitted(&plugin, &mut session, &mut log).await;

    assert_eq!(result, PluginRunningResult::GoodNext);
    assert_eq!(log.render_for_test(), "err: mirror body stage frozen");
    // Cancellation is already ready and wins without polling the body/send future.
    assert_finished(&mut events, &plugin, ("body_abandoned", 0, 0)).await;
}

#[tokio::test]
async fn invalid_mirror_targets_are_cold_and_never_use_session_or_writer() {
    for backend in [
        serde_json::json!({"name":"bad/name","namespace":TEST_NS,"port":TEST_PORT}),
        serde_json::json!({"name":TEST_SERVICE,"namespace":"bad/ns","port":TEST_PORT}),
        serde_json::json!({"name":TEST_SERVICE,"namespace":TEST_NS,"group":"core","port":TEST_PORT}),
        serde_json::json!({"name":TEST_SERVICE,"namespace":TEST_NS,"port":0}),
    ] {
        let config = serde_json::from_value(serde_json::json!({"backendRef":backend})).unwrap();
        let mut plugin = owned_plugin(config, MirrorTuning::default());
        assert!(plugin.dispatch.target.is_err());
        let mut events = observe_writer(&mut plugin);
        let mut session = MockPluginSession::new();
        let mut log = PluginLog::new("RequestMirror");
        assert_eq!(
            plugin.run_request(&mut session, &mut log).await,
            PluginRunningResult::GoodNext
        );
        assert!(events.try_recv().is_err());
        assert_eq!(
            plugin.dispatch.semaphore.available_permits(),
            plugin.dispatch.tuning.max_concurrent
        );
    }
    insert_test_endpoint_slice();
    let mut plugin = test_plugin();
    let key = plugin.dispatch.target.as_ref().ok().unwrap().service_key.clone();
    assert_eq!(key, format!("{TEST_NS}/{TEST_SERVICE}"));
    // The runtime target is immutable even if diagnostic config is changed in this private test.
    plugin.config.backend_ref.name = "decoy".into();
    assert!(plugin.dispatch.resolve_target(true, 0).is_ok());
    assert_eq!(plugin.dispatch.target.as_ref().ok().unwrap().service_key, key);
}
