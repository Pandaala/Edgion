use super::super::request::WasmRequestState;
use super::super::vm_manager::tests::guest_bytes;
use super::super::vm_manager::ModuleEntry;
use super::*;
use crate::plugins::runtime::traits::session::MockPluginSession;
use parking_lot::Mutex;

fn plugin() -> Arc<WasmPlugin> {
    let mut config = guest_bytes(
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../edgion-tests/wasm/artifacts/lifecycle_demo.wasm"
        ))
        .unwrap(),
    );
    config.response = WasmResponseHooks {
        headers: true,
        body: true,
        trailers: true,
    };
    Arc::new(super::super::plugin::tests::actual_plugin(&config))
}

struct SessionState {
    owners: Arc<Mutex<WasmRequestState>>,
    body: Arc<Mutex<Vec<Box<dyn StreamingResponseProcessor>>>>,
    trailers: Arc<Mutex<Vec<Box<dyn UpstreamResponseTrailer>>>>,
}

fn session(marker: &'static str, header_eos: bool) -> (MockPluginSession, SessionState) {
    let owners = Arc::new(Mutex::new(WasmRequestState::default()));
    let body = Arc::new(Mutex::new(Vec::new()));
    let trailers = Arc::new(Mutex::new(Vec::new()));
    let mut s = MockPluginSession::new();
    let o = owners.clone();
    s.expect_install_wasm_binding()
        .returning(move |binding| o.lock().install(binding));
    let o = owners.clone();
    s.expect_wasm_binding().returning(move |id| o.lock().get(id));
    let b = body.clone();
    s.expect_install_attached_response_processor()
        .returning(move |processor| {
            b.lock().push(processor);
            true
        });
    let t = trailers.clone();
    s.expect_install_upstream_response_trailer()
        .returning(move |processor| {
            t.lock().push(processor);
            true
        });
    s.expect_request_headers()
        .returning(move || vec![("x-lifecycle-id".into(), marker.into())]);
    s.expect_get_path().return_const("/".to_string());
    s.expect_get_method().return_const("POST".to_string());
    s.expect_request_header_map().return_const(http::HeaderMap::new());
    s.expect_request_uri_authority().returning(|| None);
    s.expect_remote_ip().return_const("127.0.0.1".to_string());
    s.expect_request_headers_end_stream().return_const(Some(false));
    s.expect_ctx().return_const(crate::EdgionHttpContext::new());
    s.expect_read_request_body()
        .returning(move |_| Ok(Bytes::from_static(marker.as_bytes())));
    s.expect_set_request_header()
        .withf(move |name, value| name == "x-context-request" && value == marker)
        .returning(|_, _| Ok(()));
    s.expect_response_headers()
        .returning(|| vec![(":status".into(), "200".into())]);
    s.expect_get_response_status().return_const(Some(200u16));
    s.expect_upstream_response_headers_end_stream()
        .return_const(Some(header_eos));
    s.expect_set_response_header()
        .withf(move |name, value| name == "x-context-response" && value == marker)
        .returning(|_, _| Ok(()));
    (s, SessionState { owners, body, trailers })
}

fn counter(entry: &ModuleEntry, key: &str) -> Option<u64> {
    entry
        .shared_data_for_test()
        .get(key)
        .map(|(value, _)| u64::from_le_bytes(value.try_into().unwrap()))
}

async fn start(plugin: &Arc<WasmPlugin>, session: &mut MockPluginSession) {
    let mut log = PluginLog::new("Wasm");
    assert_eq!(
        RequestFilter::run_request(plugin, session, &mut log).await,
        PluginRunningResult::GoodNext
    );
    assert_eq!(
        UpstreamResponse::run_upstream_response(plugin, session, &mut log).await,
        PluginRunningResult::GoodNext
    );
}

#[tokio::test]
async fn response_only_activation_requires_a_selected_export_or_context_lifecycle() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::attached::tests",
        "response_only_activation_requires_a_selected_export_or_context_lifecycle",
        "EDGION_WASM_EMPTY_SUBSCRIPTION_CHILD",
        "response_only_activation_requires_a_selected_export_or_context_lifecycle",
        || async {
            use super::super::admission::{initialize, WasmLimits};

            initialize(WasmLimits {
                max_instances: 1,
                max_idle_instances: 1,
                ..Default::default()
            })
            .unwrap();
            for (callback, needs_context, selected_body) in [
                (
                    r#"(func (export "proxy_on_response_headers") (param i32 i32 i32) (result i32) unreachable)"#,
                    false,
                    false,
                ),
                (
                    r#"(func (export "proxy_on_done") (param i32) (result i32) i32.const 1)"#,
                    true,
                    false,
                ),
                (
                    r#"(func (export "proxy_on_response_body") (param i32 i32 i32) (result i32) i32.const 0)"#,
                    true,
                    true,
                ),
            ] {
                let guest = wat::parse_str(format!(r#"(module (memory (export "memory") 1) {callback})"#)).unwrap();
                let mut config = guest_bytes(guest);
                config.request_hooks = false;
                config.response.body = true;
                config.fail_open = false;
                let plugin = Arc::new(super::super::plugin::tests::actual_plugin(&config));
                let entry = plugin.runtime.select().unwrap();
                let (mut first, first_state) = session("first", false);
                start(&plugin, &mut first).await;
                if needs_context {
                    assert_eq!(entry.pool_len(), 0, "the exported callback needs a live HTTP context");
                    if selected_body {
                        assert_eq!(first_state.body.lock().len(), 1);
                    }
                } else {
                    let (mut second, second_state) = session("second", false);
                    start(&plugin, &mut second).await;
                    assert_eq!(entry.pool_len(), 1, "both responses leave the only VM idle");
                    for state in [&first_state, &second_state] {
                        assert!(state.body.lock().is_empty());
                        assert!(state.trailers.lock().is_empty());
                    }
                    assert!(second_state.owners.lock().finish());
                }
                assert!(first_state.owners.lock().finish());
                assert_eq!(entry.pool_len(), 1);
            }
        },
    )
    .await;
}

#[tokio::test]
async fn response_only_entries_keep_separate_stream_contexts_without_request_callbacks() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::attached::tests",
        "response_only_entries_keep_separate_stream_contexts_without_request_callbacks",
        "EDGION_WASM_RESPONSE_ONLY_CHILD",
        "response_only_entries_keep_separate_stream_contexts_without_request_callbacks",
        || async {
            let guest = wat::parse_str(
                r#"(module
                (memory (export "memory") 1)
                (global $id (mut i32) (i32.const 0))
                (global $bytes (mut i32) (i32.const 0))
                (global $ended (mut i32) (i32.const 0))
                (global $chunks (mut i32) (i32.const 0))
                (func (export "proxy_on_context_create") (param $id i32) (param i32)
                    (global.set $id (local.get $id))
                    (global.set $ended (i32.const 0))
                    (global.set $chunks (i32.const 0))
                    (global.set $bytes (i32.const 0)))
                (func (export "proxy_on_request_headers") (param i32 i32 i32) (result i32) unreachable)
                (func (export "proxy_on_request_body") (param i32 i32 i32) (result i32) unreachable)
                (func (export "proxy_on_response_body") (param $id i32) (param $size i32) (param $eos i32) (result i32)
                    (if (i32.ne (local.get $id) (global.get $id)) (then unreachable))
                    (if (global.get $ended) (then unreachable))
                    (global.set $ended (local.get $eos))
                    (global.set $chunks (i32.add (global.get $chunks) (i32.const 1)))
                    (global.set $bytes (i32.add (global.get $bytes) (local.get $size)))
                    i32.const 0)
                (func (export "proxy_on_done") (param i32) (result i32)
                    (i32.and (global.get $ended)
                        (i32.or (i32.and (i32.eq (global.get $chunks) (i32.const 1))
                                         (i32.eqz (global.get $bytes)))
                                (i32.and (i32.eq (global.get $chunks) (i32.const 2))
                                         (i32.eq (global.get $bytes) (i32.const 8)))))))"#,
            )
            .unwrap();
            let mut config = guest_bytes(guest);
            config.request_hooks = false;
            config.response.body = true;
            let selected = config.artifact_refs[0].name.clone();
            config.artifact_refs.insert(
                0,
                serde_json::from_value(serde_json::json!({
                    "name":"private", "namespace":"forbidden"
                }))
                .unwrap(),
            );
            let entries = [
                Arc::new(super::super::plugin::tests::actual_plugin(&config)),
                Arc::new(super::super::plugin::tests::actual_plugin(&config)),
            ];
            let (mut request, state) = session("unused", false);
            let mut log = PluginLog::new("Wasm");
            for plugin in &entries {
                let module = plugin.runtime.select().unwrap();
                assert_eq!(
                    RequestFilter::run_request(plugin, &mut request, &mut log).await,
                    PluginRunningResult::GoodNext
                );
                assert_eq!(module.pool_len(), 1, "pending binding took a VM");
            }
            assert!(log.render_for_test().is_empty());
            // Retire one deployment before activation. Its pinned decision must
            // survive even though a fresh selection would now be unavailable.
            super::super::vm_manager::artifacts::publish(
                std::slice::from_ref(&entries[1].runtime),
                &[],
                &Default::default(),
                || {},
            );
            assert!(entries[1].runtime.select().is_none());
            for plugin in &entries {
                for _ in 0..2 {
                    assert_eq!(
                        plugin.run_upstream_response(&mut request, &mut log).await,
                        PluginRunningResult::GoodNext
                    );
                }
            }
            let expected = format!("wasm fallback=default/{selected}");
            assert_eq!(log.render_for_test(), format!("{expected}\n{expected}"));
            let mut observers = std::mem::take(&mut *state.body.lock());
            assert_eq!(observers.len(), entries.len(), "one observer per matched entry");
            let mut sink = ResponseBodySink::new();
            for (data, eos) in [(b"abc".as_slice(), false), (b"defgh".as_slice(), true)] {
                for observer in &mut observers {
                    observer
                        .on_chunk(
                            &mut Some(Bytes::from_static(data)),
                            eos,
                            ResponseStreamKind::None,
                            &mut sink,
                            &mut request,
                        )
                        .await;
                }
            }
            assert!(
                state.owners.lock().finish(),
                "each context must close with exactly eight bytes"
            );
            // Only a delivered headers hook can consume header EOS. A body-only
            // subscriber can still observe the driver's terminal empty event once.
            let (mut empty, state) = session("unused", true);
            start(&entries[0], &mut empty).await;
            let mut observer = state.body.lock().pop().unwrap();
            for _ in 0..2 {
                observer
                    .on_chunk(&mut None, true, ResponseStreamKind::None, &mut sink, &mut empty)
                    .await;
            }
            assert!(
                state.owners.lock().finish(),
                "empty body must see one terminal callback"
            );
        },
    )
    .await;
}

#[tokio::test]
async fn sdk_fields_survive_interleaved_requests_chunks_trailers_and_generation_retirement() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::attached::tests",
        "sdk_fields_survive_interleaved_requests_chunks_trailers_and_generation_retirement",
        "EDGION_R0001_ISOLATED_TEST_CHILD",
        "sdk_fields_survive_interleaved_requests_chunks_trailers_and_generation_retirement",
        || async {
            let plugin = plugin();
            let entry = plugin.runtime.select().unwrap();
            let (mut a, a_state) = session("A", false);
            let (mut b, b_state) = session("B", false);
            start(&plugin, &mut a).await;
            start(&plugin, &mut b).await;
            let mut a_body = a_state.body.lock().pop().unwrap();
            let mut b_body = b_state.body.lock().pop().unwrap();
            let mut a_trailers = a_state.trailers.lock().pop().unwrap();
            let mut b_trailers = b_state.trailers.lock().pop().unwrap();
            // A rebuilt configured generation has distinct mutable state. Old bindings
            // remain executable even after their plugin owner stops its background task.
            let replacement = self::plugin();
            let replacement_entry = replacement.runtime.select().unwrap();
            assert!(!Arc::ptr_eq(&entry, &replacement_entry));
            drop(plugin);
            let mut sink = ResponseBodySink::new();
            for _ in 0..3 {
                a_body
                    .on_event(
                        &mut Some(Bytes::from_static(b"aa")),
                        StreamingResponseEvent::Data { end_of_stream: false },
                        ResponseStreamKind::None,
                        &mut sink,
                        &mut a,
                    )
                    .await;
                b_body
                    .on_event(
                        &mut Some(Bytes::from_static(b"bbb")),
                        StreamingResponseEvent::Data { end_of_stream: false },
                        ResponseStreamKind::None,
                        &mut sink,
                        &mut b,
                    )
                    .await;
            }
            a_body
                .on_event(
                    &mut Some(Bytes::from_static(b"tail")),
                    StreamingResponseEvent::TerminalBeforeTrailers,
                    ResponseStreamKind::None,
                    &mut sink,
                    &mut a,
                )
                .await;
            assert_eq!(counter(&entry, "A:eos"), None);
            let mut trailers = http::HeaderMap::new();
            trailers.insert("x-lifecycle-trailer", "A".parse().unwrap());
            let mut log = PluginLog::new("Wasm");
            a_trailers
                .run_upstream_response_trailer(Some(&mut trailers), &mut a, &mut log)
                .await;
            b_body
                .on_event(
                    &mut None,
                    StreamingResponseEvent::TerminalWithoutTrailers,
                    ResponseStreamKind::None,
                    &mut sink,
                    &mut b,
                )
                .await;
            b_trailers.run_upstream_response_trailer(None, &mut b, &mut log).await;
            assert_eq!(counter(&entry, "A:bytes"), Some(10));
            assert_eq!(counter(&entry, "B:bytes"), Some(9));
            assert_eq!(counter(&entry, "A:chunks"), Some(4));
            assert_eq!(counter(&entry, "B:chunks"), Some(4));
            assert_eq!(counter(&entry, "A:trailers"), Some(1));
            assert_eq!(counter(&entry, "A:eos"), Some(1));
            assert_eq!(counter(&entry, "B:eos"), Some(1));
            assert!(a_state.owners.lock().finish());
            assert!(b_state.owners.lock().finish());
            assert!(a_state.owners.lock().finish());
            assert_eq!(counter(&entry, "A:done"), Some(1));
            assert_eq!(counter(&entry, "B:done"), Some(1));
            assert_eq!(counter(&replacement_entry, "A:done"), None);
        },
    )
    .await;
}

#[tokio::test]
async fn sdk_header_eos_suppresses_duplicate_body_and_cancellation_never_calls_done() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::attached::tests",
        "sdk_header_eos_suppresses_duplicate_body_and_cancellation_never_calls_done",
        "EDGION_R0001_ISOLATED_TEST_CHILD",
        "sdk_header_eos_suppresses_duplicate_body_and_cancellation_never_calls_done",
        || async {
            let plugin = plugin();
            let entry = plugin.runtime.select().unwrap();
            let (mut s, state) = session("empty", true);
            start(&plugin, &mut s).await;
            let mut body = state.body.lock().pop().unwrap();
            let mut sink = ResponseBodySink::new();
            body.on_event(
                &mut None,
                StreamingResponseEvent::TerminalWithoutTrailers,
                ResponseStreamKind::None,
                &mut sink,
                &mut s,
            )
            .await;
            assert_eq!(counter(&entry, "empty:chunks"), None);
            assert_eq!(counter(&entry, "empty:eos"), Some(1));
            body.release_inflight();
            assert!(state.owners.lock().finish());
            assert_eq!(counter(&entry, "empty:done"), None);
        },
    )
    .await;
}

#[tokio::test]
async fn sdk_timer_root_fields_survive_multiple_rounds() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::attached::tests",
        "sdk_timer_root_fields_survive_multiple_rounds",
        "EDGION_R0001_ISOLATED_TEST_CHILD",
        "sdk_timer_root_fields_survive_multiple_rounds",
        || async {
            let plugin = plugin();
            let entry = plugin.runtime.select().unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if counter(&entry, "root-ticks").is_some_and(|n| n >= 3) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            let (mut s, state) = session("deny", false);
            let mut log = PluginLog::new("Wasm");
            assert!(matches!(
                RequestFilter::run_request(&plugin, &mut s, &mut log).await,
                PluginRunningResult::ErrResponse { status: 403, .. }
            ));
            assert!(state.owners.lock().finish());
            assert_eq!(counter(&entry, "deny:done"), Some(1));
        },
    )
    .await;
}

#[tokio::test]
async fn attached_body_deadline_discards_binding_and_preserves_later_chunks() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::attached::tests",
        "attached_body_deadline_discards_binding_and_preserves_later_chunks",
        "EDGION_R0001_ISOLATED_TEST_CHILD",
        "attached_body_deadline_discards_binding_and_preserves_later_chunks",
        || async {
            let guest = wat::parse_str(
                r#"(module
                  (memory (export "memory") 1)
                  (func (export "proxy_on_memory_allocate") (param i32) (result i32) i32.const 1024)
                  (func (export "proxy_on_context_create") (param i32 i32))
                  (func (export "proxy_on_vm_start") (param i32 i32) (result i32) i32.const 1)
                  (func (export "proxy_on_configure") (param i32 i32) (result i32) i32.const 1)
                  (func (export "proxy_on_request_headers") (param i32 i32 i32) (result i32) i32.const 0)
                  (func (export "proxy_on_response_body") (param i32 i32 i32) (result i32)
                    (loop $busy (br $busy)) i32.const 0)
                  (func (export "proxy_on_done") (param i32) (result i32) unreachable)
                  (func (export "proxy_on_delete") (param i32) unreachable)
                )"#,
            )
            .unwrap();
            let mut config = guest_bytes(guest);
            config.timeout_ms = 10_000;
            config.response.body = true;
            let plugin = Arc::new(super::super::plugin::tests::actual_plugin(&config));
            let entry = plugin.runtime.select().unwrap();
            let (mut s, state) = session("timeout", false);
            s.expect_record_error()
                .withf(|error| *error == EdgionErrorCode::WasmExecutionError)
                .times(1)
                .return_const(());
            start(&plugin, &mut s).await;
            let binding = state.owners.lock().get(&plugin.identity).unwrap();
            let mut processor = state.body.lock().pop().unwrap();
            let mut sink = ResponseBodySink::new();
            let mut chunk = Some(Bytes::from_static(b"first"));
            let started = std::time::Instant::now();
            processor
                .on_chunk(&mut chunk, false, ResponseStreamKind::None, &mut sink, &mut s)
                .await;
            // The body budget is 1s plus epoch slack, not the request's 10s.
            // Leave ample scheduling headroom while rejecting the original bug.
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            assert_eq!(chunk.as_deref(), Some(b"first".as_slice()));
            assert!(binding.take().is_none());
            assert_eq!(entry.pool_len(), 0);

            let mut later = Some(Bytes::from_static(b"later"));
            processor
                .on_chunk(&mut later, true, ResponseStreamKind::None, &mut sink, &mut s)
                .await;
            assert_eq!(later.as_deref(), Some(b"later".as_slice()));
            assert!(state.owners.lock().finish());
            assert_eq!(entry.pool_len(), 0);
        },
    )
    .await;
}

#[tokio::test]
async fn trailer_snapshot_bounds_preserve_guest_dispatch_and_cleanup() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::attached::tests",
        "trailer_snapshot_bounds_preserve_guest_dispatch_and_cleanup",
        "EDGION_R0001_ISOLATED_TEST_CHILD",
        "trailer_snapshot_bounds_preserve_guest_dispatch_and_cleanup",
        || async {
            for (fields, bytes, accepted) in [
                (1023, None, true),
                (1024, None, true),
                (1025, None, false),
                (2, Some(65535), true),
                (2, Some(65536), true),
                (2, Some(65537), false),
            ] {
                let plugin = plugin();
                let entry = plugin.runtime.select().unwrap();
                let (mut session, state) = session("limits", false);
                session
                    .expect_record_error()
                    .withf(|error| *error == EdgionErrorCode::WasmExecutionError)
                    .times(usize::from(!accepted))
                    .return_const(());
                start(&plugin, &mut session).await;
                let mut observer = state.trailers.lock().pop().unwrap();
                let mut trailers = http::HeaderMap::new();
                trailers.insert("x-lifecycle-trailer", "limits".parse().unwrap());
                if let Some(bytes) = bytes {
                    let base = "x-lifecycle-trailer".len() + "limits".len() + "x-pad".len();
                    trailers.insert("x-pad", http::HeaderValue::from_str(&"a".repeat(bytes - base)).unwrap());
                    assert_eq!(
                        trailers.iter().map(|(k, v)| k.as_str().len() + v.len()).sum::<usize>(),
                        bytes
                    );
                } else {
                    for _ in 1..fields {
                        trailers.append("x-extra", "a".parse().unwrap());
                    }
                }
                assert_eq!(trailers.len(), fields);
                let original = trailers.clone();
                let mut log = PluginLog::new("Wasm");
                for _ in 0..2 {
                    assert!(matches!(
                        observer
                            .run_upstream_response_trailer(Some(&mut trailers), &mut session, &mut log)
                            .await,
                        UpstreamTrailerResult::Continue
                    ));
                    assert_eq!(trailers, original);
                }
                assert_eq!(counter(&entry, "limits:trailers"), accepted.then_some(1));
                assert!(state.owners.lock().finish());
                assert!(state.owners.lock().finish());
                assert_eq!(counter(&entry, "limits:done"), accepted.then_some(1));
            }
        },
    )
    .await;
}
