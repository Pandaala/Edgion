#![allow(clippy::field_reassign_with_default)]

use super::*;
use edgion_resources::plugin_configs::ExtProcConfig;

impl ExtProc {
    fn apply_response_headers_response(
        &self,
        session: &mut dyn PluginSession,
        log: &mut PluginLog,
        mut common: CommonResponse,
    ) -> PluginRunningResult {
        if let Err(detail) = validate_response_headers_common(&mut common, &self.rules) {
            return self.fail_mode(session, log, "bad verdict", Some(detail));
        }
        self.apply_validated_response(session, log, common);
        PluginRunningResult::GoodNext
    }

    fn build(config: &ExtProcConfig) -> Option<Self> {
        let owner = super::super::client::tests::actual_owner(config);
        let prepared = edgion_resources::resources::refs::plugin_fields::PreparedPluginReferences::from_plugins(&owner);
        let binding = prepared.bind(&owner).unwrap();
        let entry = binding.request_entries().next().unwrap();
        Self::build_with_identity(
            &entry,
            &edgion_common::link_sys_core::outbound_tls::outbound_global_default(),
            "test/requestPlugins/#0".to_string(),
        )
    }
}

use crate::plugins::runtime::traits::session::MockPluginSession;
use edgion_common::ext_proc::proto::external_processor_server::{ExternalProcessor, ExternalProcessorServer};
use edgion_common::ext_proc::proto::{HeadersResponse, ProcessingMode as WireProcessingMode, ProcessingResponse};
use edgion_resources::plugin_configs::{BodySendMode, GrpcServiceConfig, HeaderSendMode};
use parking_lot::Mutex;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};

#[test]
fn response_terminal_plan_uses_real_header_eos_and_both_future_phases() {
    let mut mode = ProcessingMode::default();
    mode.response_body_mode = BodySendMode::Streamed;
    mode.response_trailer_mode = HeaderSendMode::Send;
    assert_eq!(
        response_terminal_plan(&mode, false),
        ResponseTerminalPlan {
            header_last: false,
            install_body: true,
            install_trailer: true,
        }
    );
    assert_eq!(
        response_terminal_plan(&mode, true),
        ResponseTerminalPlan {
            header_last: true,
            install_body: false,
            install_trailer: false,
        }
    );

    mode.response_body_mode = BodySendMode::None;
    assert_eq!(
        response_terminal_plan(&mode, false),
        ResponseTerminalPlan {
            header_last: false,
            install_body: false,
            install_trailer: true,
        }
    );
    mode.response_trailer_mode = HeaderSendMode::Skip;
    assert!(response_terminal_plan(&mode, false).header_last);
}

#[derive(Clone, Copy)]
enum LiveOverrideOn {
    RequestHeaders,
    ResponseHeaders,
}

struct LiveHalfCloseProcessor {
    override_on: LiveOverrideOn,
    mode_override: WireProcessingMode,
    observed: Mutex<Option<tokio::sync::oneshot::Sender<(usize, bool, bool)>>>,
}

#[tonic::async_trait]
impl ExternalProcessor for LiveHalfCloseProcessor {
    type ProcessStream = ReceiverStream<Result<ProcessingResponse, tonic::Status>>;

    async fn process(
        &self,
        request: tonic::Request<tonic::Streaming<ProcessingRequest>>,
    ) -> Result<tonic::Response<Self::ProcessStream>, tonic::Status> {
        let mut inbound = request.into_inner();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let observed = self.observed.lock().take();
        let override_on = self.override_on;
        let mode_override = self.mode_override;
        tokio::spawn(async move {
            let mut phases = 0;
            let observation = loop {
                match inbound.message().await {
                    Ok(Some(message)) => {
                        phases += 1;
                        let (response, attach_override) = match message.request {
                            Some(processing_request::Request::RequestHeaders(_)) => (
                                processing_response::Response::RequestHeaders(HeadersResponse::default()),
                                matches!(override_on, LiveOverrideOn::RequestHeaders),
                            ),
                            Some(processing_request::Request::ResponseHeaders(_)) => (
                                processing_response::Response::ResponseHeaders(HeadersResponse::default()),
                                matches!(override_on, LiveOverrideOn::ResponseHeaders),
                            ),
                            _ => break (phases, false, false),
                        };
                        if tx
                            .send(Ok(ProcessingResponse {
                                response: Some(response),
                                mode_override: attach_override.then_some(mode_override),
                            }))
                            .await
                            .is_err()
                        {
                            break (phases, false, true);
                        }
                    }
                    Ok(None) => break (phases, true, false),
                    Err(_) => break (phases, false, true),
                }
            };
            drop(tx);
            if let Some(observed) = observed {
                let _ = observed.send(observation);
            }
        });
        Ok(tonic::Response::new(ReceiverStream::new(rx)))
    }
}

async fn spawn_live_half_close_processor(
    override_on: LiveOverrideOn,
    mode_override: WireProcessingMode,
) -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Receiver<(usize, bool, bool)>,
    tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (observed_tx, observed_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(ExternalProcessorServer::new(LiveHalfCloseProcessor {
                override_on,
                mode_override,
                observed: Mutex::new(Some(observed_tx)),
            }))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    (address, observed_rx, server)
}

struct LiveImmediateProcessor {
    observed: Mutex<Option<tokio::sync::oneshot::Sender<(usize, bool, bool)>>>,
}

#[tonic::async_trait]
impl ExternalProcessor for LiveImmediateProcessor {
    type ProcessStream = ReceiverStream<Result<ProcessingResponse, tonic::Status>>;

    async fn process(
        &self,
        request: tonic::Request<tonic::Streaming<ProcessingRequest>>,
    ) -> Result<tonic::Response<Self::ProcessStream>, tonic::Status> {
        let mut inbound = request.into_inner();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let observed = self.observed.lock().take();
        tokio::spawn(async move {
            let mut phases = 0;
            let mut clean_eof = false;
            let mut cancelled = false;
            while let Ok(Some(message)) = inbound.message().await {
                phases += 1;
                let response = match message.request {
                    Some(processing_request::Request::RequestHeaders(_)) => {
                        processing_response::Response::ImmediateResponse(ImmediateResponse {
                            status: Some(edgion_common::ext_proc::proto::HttpStatus { code: 403 }),
                            headers: Some(edgion_common::ext_proc::proto::HeaderMutation {
                                set_headers: vec![edgion_common::ext_proc::proto::HeaderValueOption {
                                    header: Some(edgion_common::ext_proc::proto::HeaderValue {
                                        key: "x-ext-proc-denied".to_string(),
                                        value: String::new(),
                                        raw_value: b"1".to_vec(),
                                    }),
                                    append_action:
                                        edgion_common::ext_proc::proto::HeaderAppendAction::OverwriteIfExistsOrAdd
                                            as i32,
                                    keep_empty_value: false,
                                }],
                                remove_headers: Vec::new(),
                            }),
                            ..Default::default()
                        })
                    }
                    Some(processing_request::Request::ResponseHeaders(_)) => {
                        processing_response::Response::ResponseHeaders(HeadersResponse {
                            response: Some(CommonResponse::default()),
                        })
                    }
                    _ => break,
                };
                if tx
                    .send(Ok(ProcessingResponse {
                        response: Some(response),
                        mode_override: None,
                    }))
                    .await
                    .is_err()
                {
                    cancelled = true;
                    break;
                }
            }
            if !cancelled {
                match inbound.message().await {
                    Ok(None) => clean_eof = true,
                    Ok(Some(_)) => phases += 1,
                    Err(_) => cancelled = true,
                }
            }
            drop(tx);
            if let Some(observed) = observed {
                let _ = observed.send((phases, clean_eof, cancelled));
            }
        });
        Ok(tonic::Response::new(ReceiverStream::new(rx)))
    }
}

async fn spawn_live_immediate_processor() -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Receiver<(usize, bool, bool)>,
    tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (observed_tx, observed_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(ExternalProcessorServer::new(LiveImmediateProcessor {
                observed: Mutex::new(Some(observed_tx)),
            }))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    (address, observed_rx, server)
}

fn terminal_reduction(base: &ProcessingMode) -> ProcessingMode {
    ProcessingMode {
        request_header_mode: HeaderSendMode::Skip,
        response_header_mode: base.response_header_mode,
        request_body_mode: BodySendMode::None,
        response_body_mode: BodySendMode::None,
        response_trailer_mode: HeaderSendMode::Skip,
    }
}

fn wire_terminal_reduction(response_header_mode: HeaderSendMode) -> WireProcessingMode {
    WireProcessingMode {
        request_header_mode: edgion_common::ext_proc::proto::processing_mode::HeaderSendMode::Skip as i32,
        response_header_mode: match response_header_mode {
            HeaderSendMode::Send => edgion_common::ext_proc::proto::processing_mode::HeaderSendMode::Send as i32,
            HeaderSendMode::Skip => edgion_common::ext_proc::proto::processing_mode::HeaderSendMode::Skip as i32,
        },
        request_body_mode: edgion_common::ext_proc::proto::processing_mode::BodySendMode::None as i32,
        response_body_mode: edgion_common::ext_proc::proto::processing_mode::BodySendMode::None as i32,
        request_trailer_mode: edgion_common::ext_proc::proto::processing_mode::HeaderSendMode::Skip as i32,
        response_trailer_mode: edgion_common::ext_proc::proto::processing_mode::HeaderSendMode::Skip as i32,
    }
}

fn expect_empty_request_headers(session: &mut MockPluginSession) {
    session.expect_get_method().return_const("POST".to_string());
    session.expect_get_uri().return_const("/half-close".to_string());
    session.expect_request_header_map().return_const(http::HeaderMap::new());
}

async fn assert_clean_half_close(
    path: &str,
    observed: tokio::sync::oneshot::Receiver<(usize, bool, bool)>,
    server: tokio::task::JoinHandle<Result<(), tonic::transport::Error>>,
) {
    let (phases, clean_eof, cancelled) = tokio::time::timeout(std::time::Duration::from_secs(2), observed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(phases, 1, "{path} sent a phase after its dynamic terminal reduction");
    assert!(clean_eof, "{path} did not produce processor-side EOF");
    assert!(!cancelled, "{path} was observed as cancellation");
    server.abort();
}

fn streamed_config(failure_mode_allow: bool, header_send: bool) -> ExtProcConfig {
    use edgion_resources::plugin_configs::{BodySendMode, HeaderSendMode};
    let mut config = test_config(failure_mode_allow);
    config.processing_mode.request_body_mode = BodySendMode::Streamed;
    if !header_send {
        config.processing_mode.request_header_mode = HeaderSendMode::Skip;
    }
    config
}

/// STREAMED on a session that cannot supply the transport fact
/// (custom-connector, subrequest, mocks) must fail per policy, before any
/// network work.
#[tokio::test]
async fn streamed_without_transport_fact_fails_per_policy() {
    let ext_proc = ExtProc::build(&streamed_config(false, true)).expect("build must not dial");
    let mut session = MockPluginSession::new();
    session.expect_install_attached_ext_proc().times(1).return_const(true);
    session.expect_request_headers_end_stream().return_const(None);
    session
        .expect_record_outcome()
        .withf(|outcome, value| matches!(outcome, DyeOutcome::FailClose) && value == "streamed-unsupported")
        .times(1)
        .return_const(());
    let mut log = PluginLog::new("ExtProc");
    let result = ext_proc.run_request(&mut session, &mut log).await;
    assert!(matches!(result, PluginRunningResult::ErrResponse { status: 500, .. }));
}

/// SKIP headers + a body-bearing request: the handler installs without any
/// network exchange, and the request-stage verdict is GoodNext.
#[tokio::test]
async fn streamed_skip_headers_installs_handler_without_network() {
    let ext_proc = ExtProc::build(&streamed_config(false, false)).expect("build must not dial");
    let mut session = MockPluginSession::new();
    session.expect_install_attached_ext_proc().times(1).return_const(true);
    session.expect_request_headers_end_stream().return_const(Some(false));
    session.expect_current_dye_plan().return_const(None);
    session
        .expect_install_request_body_stream_handler()
        .times(1)
        .return_const(true);
    let mut log = PluginLog::new("ExtProc");
    let result = ext_proc.run_request(&mut session, &mut log).await;
    assert!(matches!(result, PluginRunningResult::GoodNext));
}

#[tokio::test]
async fn constructor_normalizes_allowed_override_modes() {
    let mut config = test_config(false);
    config.processing_mode.response_header_mode = HeaderSendMode::Send;
    config.processing_mode.response_trailer_mode = HeaderSendMode::Send;
    config.allow_mode_override = true;
    let configured = ProcessingMode {
        request_header_mode: HeaderSendMode::Send,
        response_header_mode: HeaderSendMode::Send,
        request_body_mode: BodySendMode::Skip,
        response_body_mode: BodySendMode::Skip,
        response_trailer_mode: HeaderSendMode::Send,
    };
    config.allowed_override_modes = vec![configured.clone()];
    let ext_proc = ExtProc::build(&config).expect("build must not dial");
    assert_eq!(
        ext_proc.allowed_override_modes.as_ref(),
        &[ProcessingMode {
            request_header_mode: HeaderSendMode::Skip,
            response_header_mode: HeaderSendMode::Send,
            request_body_mode: BodySendMode::None,
            response_body_mode: BodySendMode::None,
            response_trailer_mode: HeaderSendMode::Send,
        }]
    );
    assert_eq!(config.allowed_override_modes, vec![configured]);
    assert_eq!(ext_proc.mode, config.processing_mode);
    let companion = ext_proc.clone();
    assert!(Arc::ptr_eq(
        &ext_proc.allowed_override_modes,
        &companion.allowed_override_modes
    ));
}

#[tokio::test]
async fn response_framing_reservation_remains_base_mode_derived_under_override() {
    let mut config = test_config(false);
    config.processing_mode.request_header_mode = HeaderSendMode::Skip;
    config.processing_mode.response_body_mode = BodySendMode::Streamed;
    config.allow_mode_override = true;
    let mut reduction = config.processing_mode.clone();
    reduction.response_body_mode = BodySendMode::None;
    config.allowed_override_modes = vec![reduction];
    let ext_proc = ExtProc::build(&config).expect("build must not dial");

    let mut session = MockPluginSession::new();
    session
        .expect_install_attached_ext_proc()
        .withf(|_, _, reserve_framing| *reserve_framing)
        .times(1)
        .return_const(true);
    let mut log = PluginLog::new("ExtProc");
    let result = ext_proc.run_request(&mut session, &mut log).await;

    assert!(matches!(result, PluginRunningResult::GoodNext));
}

#[tokio::test]
async fn dynamic_request_header_reductions_cleanly_half_close_live_streams() {
    for (path, request_body_mode) in [
        ("streamed-request", BodySendMode::Streamed),
        ("buffered-request", BodySendMode::Buffered),
    ] {
        let base = ProcessingMode {
            request_header_mode: HeaderSendMode::Send,
            response_header_mode: HeaderSendMode::Skip,
            request_body_mode,
            response_body_mode: BodySendMode::None,
            response_trailer_mode: HeaderSendMode::Skip,
        };
        let reduction = terminal_reduction(&base);
        let (address, observed, server) = spawn_live_half_close_processor(
            LiveOverrideOn::RequestHeaders,
            wire_terminal_reduction(base.response_header_mode),
        )
        .await;
        let config = ExtProcConfig {
            grpc_service: GrpcServiceConfig {
                target: Some(address.to_string()),
                timeout_ms: 2_000,
                ..ExtProcConfig::default().grpc_service
            },
            processing_mode: base,
            allow_mode_override: true,
            allowed_override_modes: vec![reduction],
            ..Default::default()
        };
        let ext_proc = ExtProc::build(&config).unwrap();
        let mut session = MockPluginSession::new();
        session.expect_install_attached_ext_proc().return_const(true);
        expect_empty_request_headers(&mut session);
        if request_body_mode == BodySendMode::Streamed {
            session.expect_request_headers_end_stream().return_const(Some(false));
        } else {
            session
                .expect_read_request_body()
                .returning(|_| Ok(Bytes::from_static(b"prebuilt-buffered-body")));
        }

        let result = ext_proc.run_request(&mut session, &mut PluginLog::new("ExtProc")).await;
        assert!(matches!(result, PluginRunningResult::GoodNext), "{path} failed");
        assert_clean_half_close(path, observed, server).await;
    }
}

#[tokio::test]
async fn dynamic_response_header_reduction_cleanly_half_closes_live_stream() {
    let base = ProcessingMode {
        request_header_mode: HeaderSendMode::Skip,
        response_header_mode: HeaderSendMode::Send,
        request_body_mode: BodySendMode::None,
        response_body_mode: BodySendMode::Streamed,
        response_trailer_mode: HeaderSendMode::Skip,
    };
    let reduction = terminal_reduction(&base);
    let (address, observed, server) = spawn_live_half_close_processor(
        LiveOverrideOn::ResponseHeaders,
        wire_terminal_reduction(base.response_header_mode),
    )
    .await;
    let config = ExtProcConfig {
        grpc_service: GrpcServiceConfig {
            target: Some(address.to_string()),
            timeout_ms: 2_000,
            ..ExtProcConfig::default().grpc_service
        },
        processing_mode: base.clone(),
        allow_mode_override: true,
        allowed_override_modes: vec![reduction.clone()],
        ..Default::default()
    };
    let ext_proc = ExtProc::build(&config).unwrap();
    let owner = Arc::new(AttachedExtProc::new(
        ext_proc.client.clone(),
        base,
        true,
        Arc::clone(&ext_proc.allowed_override_modes),
    ));
    let mut session = MockPluginSession::new();
    session
        .expect_attached_ext_proc()
        .return_const(Some(Arc::clone(&owner)));
    session.expect_get_response_status().return_const(Some(200));
    session
        .expect_response_header_map()
        .return_const(http::HeaderMap::new());
    session
        .expect_upstream_response_headers_end_stream()
        .return_const(Some(false));

    let result = ext_proc
        .run_upstream_response(&mut session, &mut PluginLog::new("ExtProc"))
        .await;
    assert!(matches!(result, PluginRunningResult::GoodNext));
    assert_clean_half_close("response-body", observed, server).await;
}

#[tokio::test]
async fn disabled_request_header_immediate_deactivates_response_companion_with_clean_eof() {
    let (address, observed, server) = spawn_live_immediate_processor().await;
    let config = ExtProcConfig {
        grpc_service: GrpcServiceConfig {
            target: Some(address.to_string()),
            timeout_ms: 2_000,
            ..ExtProcConfig::default().grpc_service
        },
        processing_mode: ProcessingMode {
            request_header_mode: HeaderSendMode::Send,
            response_header_mode: HeaderSendMode::Send,
            ..Default::default()
        },
        disable_immediate_response: true,
        failure_mode_allow: false,
        ..Default::default()
    };
    let ext_proc = ExtProc::build(&config).unwrap();
    let installed = Arc::new(Mutex::new(None));
    let installed_capture = Arc::clone(&installed);
    let mut request_session = MockPluginSession::new();
    request_session.expect_queue_local_reply_header_op().never();
    request_session
        .expect_install_attached_ext_proc()
        .times(1)
        .returning(move |_, owner, _| {
            *installed_capture.lock() = Some(owner);
            true
        });
    expect_empty_request_headers(&mut request_session);

    let result = ext_proc
        .run_request(&mut request_session, &mut PluginLog::new("ExtProc"))
        .await;
    assert!(matches!(result, PluginRunningResult::GoodNext));
    let owner = installed.lock().clone().expect("request owner installed");
    assert_eq!(owner.test_state(), ("suppressed", "immediate-disabled", true));

    let mut response_session = MockPluginSession::new();
    response_session
        .expect_attached_ext_proc()
        .times(1)
        .return_const(Some(owner));
    let response_result = ext_proc
        .run_upstream_response(&mut response_session, &mut PluginLog::new("ExtProc"))
        .await;
    assert!(matches!(response_result, PluginRunningResult::GoodNext));

    assert_clean_half_close("disabled-immediate", observed, server).await;
}

/// The install itself can refuse (capability re-check); the plugin must
/// then apply its failure policy rather than continue silently.
#[tokio::test]
async fn streamed_install_refusal_fails_per_policy() {
    let ext_proc = ExtProc::build(&streamed_config(true, false)).expect("build must not dial");
    let mut session = MockPluginSession::new();
    session.expect_install_attached_ext_proc().times(1).return_const(true);
    session.expect_request_headers_end_stream().return_const(Some(false));
    session.expect_current_dye_plan().return_const(None);
    session
        .expect_install_request_body_stream_handler()
        .times(1)
        .return_const(false);
    session
        .expect_record_outcome()
        .withf(|outcome, value| matches!(outcome, DyeOutcome::FailOpen) && value == "streamed-unsupported")
        .times(1)
        .return_const(());
    let mut log = PluginLog::new("ExtProc");
    let result = ext_proc.run_request(&mut session, &mut log).await;
    assert!(matches!(result, PluginRunningResult::GoodNext));
}

/// A structurally valid config (routable authority, never actually
/// dialed by these tests — `fail_mode` is exercised directly).
fn test_config(failure_mode_allow: bool) -> ExtProcConfig {
    ExtProcConfig {
        grpc_service: GrpcServiceConfig {
            target: Some("127.0.0.1:1".to_string()),
            ..ExtProcConfig::default().grpc_service
        },
        failure_mode_allow,
        ..Default::default()
    }
}

#[tokio::test]
async fn direct_construction_rejects_invalid_mutation_patterns_even_when_fail_open() {
    let mut config = test_config(true);
    config.mutation_rules = serde_json::from_str(r#"{"allow":["*"]}"#).unwrap();
    assert!(ExtProc::build(&config).is_none());
    config.mutation_rules = serde_json::from_str(r#"{"allow":["x-*"]}"#).unwrap();
    assert!(ExtProc::build(&config).is_some());
}

#[test]
fn immediate_validation_is_suppression_first_and_preserves_exact_zero() {
    use edgion_common::ext_proc::proto::{GrpcStatus, HttpStatus};

    assert!(matches!(
        immediate_action(ImmediateResponse::default(), true, &Default::default()),
        Ok(ImmediateAction::Suppress)
    ));
    assert!(immediate_action(ImmediateResponse::default(), false, &Default::default()).is_err());
    assert!(immediate_action(
        ImmediateResponse {
            status: Some(HttpStatus { code: 199 }),
            ..Default::default()
        },
        false,
        &Default::default(),
    )
    .is_err());
    assert!(immediate_action(
        ImmediateResponse {
            status: Some(HttpStatus { code: 403 }),
            grpc_status: Some(GrpcStatus { status: 17 }),
            ..Default::default()
        },
        false,
        &Default::default(),
    )
    .is_err());

    let Ok(ImmediateAction::Reply(valid)) = immediate_action(
        ImmediateResponse {
            status: Some(HttpStatus { code: 403 }),
            grpc_status: Some(GrpcStatus { status: 0 }),
            body: b"exact".to_vec(),
            ..Default::default()
        },
        false,
        &Default::default(),
    ) else {
        panic!("valid exact status must produce a reply");
    };
    assert_eq!(valid.grpc_status, Some(0));
    assert_eq!(valid.body.as_deref(), Some(&b"exact"[..]));
}

#[test]
fn immediate_reply_uses_exact_grpc_result_only_for_canonical_grpc() {
    let mut grpc_session = MockPluginSession::new();
    grpc_session.expect_is_grpc_request().return_const(true);
    let mut log = PluginLog::new("ExtProc");
    let result = immediate_reply(
        &mut grpc_session,
        &mut log,
        ValidatedImmediateResponse {
            status: 403,
            grpc_status: Some(8),
            headers: None,
            body: Some(Bytes::from_static(b"quota")),
        },
    );
    assert_eq!(
        result,
        PluginRunningResult::ErrGrpcError {
            grpc_status: 8,
            message: Some("quota".to_string())
        }
    );

    let mut http_session = MockPluginSession::new();
    http_session.expect_is_grpc_request().return_const(false);
    let mut log = PluginLog::new("ExtProc");
    let result = immediate_reply(
        &mut http_session,
        &mut log,
        ValidatedImmediateResponse {
            status: 403,
            grpc_status: Some(8),
            headers: None,
            body: Some(Bytes::from_static(b"denied")),
        },
    );
    assert_eq!(
        result,
        PluginRunningResult::ErrResponse {
            status: 403,
            body: Some(Bytes::from_static(b"denied"))
        }
    );

    let mut grpc_without_exact = MockPluginSession::new();
    grpc_without_exact.expect_is_grpc_request().return_const(true);
    let mut log = PluginLog::new("ExtProc");
    let result = immediate_reply(
        &mut grpc_without_exact,
        &mut log,
        ValidatedImmediateResponse {
            status: 403,
            grpc_status: None,
            headers: None,
            body: Some(Bytes::from_static(b"mapped")),
        },
    );
    assert_eq!(
        result,
        PluginRunningResult::ErrResponse {
            status: 403,
            body: Some(Bytes::from_static(b"mapped"))
        }
    );
}

#[test]
fn immediate_body_preserves_binary_bytes_and_allocation() {
    let body = vec![0, 0xff, b'a', 0x80];
    let allocation = body.as_ptr();
    let Ok(ImmediateAction::Reply(valid)) = immediate_action(
        ImmediateResponse {
            status: Some(edgion_common::ext_proc::proto::HttpStatus { code: 403 }),
            body,
            ..Default::default()
        },
        false,
        &Default::default(),
    ) else {
        panic!("binary HTTP body must be accepted");
    };
    let body = valid.body.unwrap();
    assert_eq!(body.as_ref(), &[0, 0xff, b'a', 0x80]);
    assert_eq!(body.as_ptr(), allocation);
}

#[test]
fn immediate_reply_binary_http_body_is_unchanged() {
    for exact_status in [None, Some(0), Some(8)] {
        let mut session = MockPluginSession::new();
        session.expect_is_grpc_request().return_const(false);
        session.expect_record_error().never();
        let body = Bytes::from_static(&[0, 0xff, b'a', 0x80]);
        assert_eq!(
            immediate_reply(
                &mut session,
                &mut PluginLog::new("ExtProc"),
                ValidatedImmediateResponse {
                    status: 403,
                    grpc_status: exact_status,
                    headers: None,
                    body: Some(body.clone()),
                },
            ),
            PluginRunningResult::ErrResponse {
                status: 403,
                body: Some(body)
            }
        );
    }
}

#[test]
fn immediate_reply_exact_grpc_invalid_body_records_error_without_message() {
    let mut session = MockPluginSession::new();
    session.expect_is_grpc_request().return_const(true);
    session
        .expect_record_error()
        .withf(|code| *code == EdgionErrorCode::PluginGrpcMessageBodyNotUtf8)
        .times(1)
        .return_const(());
    assert_eq!(
        immediate_reply(
            &mut session,
            &mut PluginLog::new("ExtProc"),
            ValidatedImmediateResponse {
                status: 403,
                grpc_status: Some(0),
                headers: None,
                body: Some(Bytes::from_static(&[0xff])),
            },
        ),
        PluginRunningResult::ErrGrpcError {
            grpc_status: 0,
            message: None
        }
    );
}

#[test]
fn immediate_reply_exact_grpc_absent_body_preserves_zero() {
    let mut session = MockPluginSession::new();
    session.expect_is_grpc_request().return_const(true);
    session.expect_record_error().never();
    assert_eq!(
        immediate_reply(
            &mut session,
            &mut PluginLog::new("ExtProc"),
            ValidatedImmediateResponse {
                status: 403,
                grpc_status: Some(0),
                headers: None,
                body: None,
            },
        ),
        PluginRunningResult::ErrGrpcError {
            grpc_status: 0,
            message: None
        }
    );
}

#[test]
fn immediate_reply_queues_mutations_for_fresh_local_reply() {
    use edgion_common::ext_proc::proto::{HeaderAppendAction, HeaderMutation, HeaderValue, HeaderValueOption};

    let mut session = MockPluginSession::new();
    session.expect_is_grpc_request().return_const(false);
    session.expect_set_response_header().never();
    session
        .expect_queue_local_reply_header_op()
        .withf(|op| {
            matches!(
                op,
                crate::PendingHeaderOp::Set { name, value }
                    if name == "x-local" && value == "reply"
            )
        })
        .times(1)
        .returning(|_| Ok(()));
    let mut log = PluginLog::new("ExtProc");
    let result = immediate_reply(
        &mut session,
        &mut log,
        ValidatedImmediateResponse {
            status: 403,
            grpc_status: None,
            headers: Some(HeaderMutation {
                set_headers: vec![HeaderValueOption {
                    header: Some(HeaderValue {
                        key: "x-local".to_string(),
                        value: "reply".to_string(),
                        raw_value: Vec::new(),
                    }),
                    append_action: HeaderAppendAction::OverwriteIfExistsOrAdd as i32,
                    keep_empty_value: false,
                }],
                remove_headers: Vec::new(),
            }),
            body: None,
        },
    );
    assert!(matches!(result, PluginRunningResult::ErrResponse { status: 403, .. }));
}

#[tokio::test]
async fn response_processor_install_failure_terminalizes_owner_per_policy() {
    for (failure_mode_allow, expected_outcome) in [(true, "fail-open"), (false, "fail-close")] {
        let ext_proc = ExtProc::build(&test_config(failure_mode_allow)).expect("build must not dial");
        let owner = AttachedExtProc::test_lazy();
        let mut session = MockPluginSession::new();
        session.expect_record_outcome().times(1).return_const(());
        let mut log = PluginLog::new("ExtProc");
        let result = ext_proc.fail_response_processor_install(&owner, &mut session, &mut log);
        assert_eq!(
            owner.test_state(),
            (expected_outcome, "response-processor-install", true)
        );
        assert_eq!(matches!(result, PluginRunningResult::GoodNext), failure_mode_allow);
    }
}

#[tokio::test]
async fn disabled_immediate_handlers_close_owner_without_mutation_or_failure() {
    let mut config = test_config(false);
    config.disable_immediate_response = true;
    let ext_proc = ExtProc::build(&config).expect("client build must not touch the network");

    let request_owner = AttachedExtProc::test_lazy();
    let mut request_session = MockPluginSession::new();
    let mut request_log = PluginLog::new("ExtProc");
    assert_eq!(
        ext_proc
            .handle_request_immediate(
                &request_owner,
                &mut request_session,
                &mut request_log,
                ImmediateResponse::default(),
            )
            .await,
        PluginRunningResult::GoodNext
    );
    assert_eq!(request_owner.test_state().0, "suppressed");

    let response_owner = AttachedExtProc::test_lazy();
    let mut response_session = MockPluginSession::new();
    let mut response_log = PluginLog::new("ExtProc");
    assert_eq!(
        ext_proc
            .handle_response_header_immediate(
                &response_owner,
                &mut response_session,
                &mut response_log,
                ImmediateResponse::default(),
            )
            .await,
        PluginRunningResult::GoodNext
    );
    assert_eq!(response_owner.test_state().0, "suppressed");
}

#[tokio::test]
async fn unsupported_common_fields_are_rejected_before_mutation() {
    use edgion_common::ext_proc::proto::{HeaderMap, HeaderValue};

    let ext_proc = ExtProc::build(&test_config(false)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session.expect_record_outcome().once().return_const(());
    session.expect_set_request_header_value().never();
    let common = CommonResponse {
        clear_route_cache: true,
        trailers: Some(HeaderMap {
            headers: vec![HeaderValue {
                key: "x-late".to_string(),
                value: "value".to_string(),
                raw_value: Vec::new(),
            }],
        }),
        ..Default::default()
    };
    let mut log = PluginLog::new("ExtProc");
    assert!(matches!(
        ext_proc
            .apply_request_common_response(&mut session, &mut log, None, common, true)
            .await,
        Err(PluginRunningResult::ErrResponse { status: 500, .. })
    ));
}

#[tokio::test]
async fn malformed_header_override_is_rejected_before_header_mutation() {
    use edgion_common::ext_proc::proto::{HeaderMutation, ProcessingMode as WireProcessingMode};
    use edgion_resources::plugin_configs::{BodySendMode, HeaderSendMode};

    let mut config = test_config(false);
    config.processing_mode.request_body_mode = BodySendMode::Buffered;
    config.allow_mode_override = true;
    config.allowed_override_modes = vec![ProcessingMode {
        request_header_mode: HeaderSendMode::Skip,
        request_body_mode: BodySendMode::None,
        ..Default::default()
    }];
    let ext_proc = ExtProc::build(&config).expect("build must not dial");
    let owner = AttachedExtProc::new(
        ext_proc.client.clone(),
        config.processing_mode.clone(),
        true,
        Arc::clone(&ext_proc.allowed_override_modes),
    );
    let before = owner.effective_mode().unwrap();
    let mut common = CommonResponse {
        header_mutation: Some(HeaderMutation::default()),
        ..Default::default()
    };
    let malformed = WireProcessingMode {
        response_header_mode: 99,
        ..Default::default()
    };

    assert!(validate_request_header_verdict(&owner, &mut common, &ext_proc.rules, false, Some(&malformed)).is_err());
    assert_eq!(owner.effective_mode().unwrap(), before);
}

#[tokio::test]
async fn response_header_common_unsupported_fields_are_rejected_before_mutation() {
    use edgion_common::ext_proc::proto::{HeaderMap, HeaderValue};

    let ext_proc = ExtProc::build(&test_config(false)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session.expect_record_outcome().once().return_const(());
    session.expect_set_response_header().never();
    let common = CommonResponse {
        clear_route_cache: true,
        trailers: Some(HeaderMap {
            headers: vec![HeaderValue {
                key: "x-late".to_string(),
                value: "value".to_string(),
                raw_value: Vec::new(),
            }],
        }),
        ..Default::default()
    };
    let mut log = PluginLog::new("ExtProc");
    assert!(matches!(
        ext_proc.apply_response_headers_response(&mut session, &mut log, common),
        PluginRunningResult::ErrResponse { status: 500, .. }
    ));
}

#[tokio::test]
async fn request_body_response_overwrites_buffered_body() {
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use edgion_common::ext_proc::proto::{body_mutation, BodyMutation, CommonResponse};

    let ext_proc = ExtProc::build(&test_config(false)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session
        .expect_overwrite_request_body()
        .withf(|body| body.as_ref() == b"processed")
        .returning(|_| Ok(()));
    let response = CommonResponse {
        body_mutation: Some(BodyMutation {
            mutation: Some(body_mutation::Mutation::Body(b"processed".to_vec())),
        }),
        ..Default::default()
    };
    let mut log = PluginLog::new("ExtProc");
    assert!(ext_proc
        .apply_request_common_response(&mut session, &mut log, None, response, true)
        .await
        .is_ok());
}

#[tokio::test]
async fn header_continue_ignores_header_phase_body_mutation() {
    use edgion_common::ext_proc::proto::{body_mutation, BodyMutation, CommonResponse};

    let ext_proc = ExtProc::build(&test_config(false)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session.expect_overwrite_request_body().never();
    let response = CommonResponse {
        status: ResponseStatus::Continue as i32,
        body_mutation: Some(BodyMutation {
            mutation: Some(body_mutation::Mutation::Body(b"must-not-apply".to_vec())),
        }),
        ..Default::default()
    };

    let mut log = PluginLog::new("ExtProc");
    assert!(ext_proc
        .apply_request_common_response(&mut session, &mut log, None, response, false)
        .await
        .is_ok());
}

#[tokio::test]
async fn request_body_response_applies_header_mutation() {
    use edgion_common::ext_proc::proto::{HeaderAppendAction, HeaderMutation, HeaderValue, HeaderValueOption};

    let ext_proc = ExtProc::build(&test_config(false)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session
        .expect_set_request_header_value()
        .withf(|name, value| name == "x-body-verdict" && value == "applied")
        .times(1)
        .returning(|_, _| Ok(()));
    let response = CommonResponse {
        header_mutation: Some(HeaderMutation {
            set_headers: vec![HeaderValueOption {
                header: Some(HeaderValue {
                    key: "x-body-verdict".to_string(),
                    value: "applied".to_string(),
                    raw_value: Vec::new(),
                }),
                append_action: HeaderAppendAction::OverwriteIfExistsOrAdd as i32,
                keep_empty_value: false,
            }],
            remove_headers: Vec::new(),
        }),
        ..Default::default()
    };

    let mut log = PluginLog::new("ExtProc");
    assert!(ext_proc
        .apply_request_common_response(&mut session, &mut log, None, response, true)
        .await
        .is_ok());
}

#[tokio::test]
async fn request_header_and_buffered_body_reject_unknown_and_malformed_common_verdicts() {
    use edgion_common::ext_proc::proto::BodyMutation;

    let ext_proc = ExtProc::build(&test_config(false)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session.expect_record_outcome().times(2).return_const(());
    let cases = [
        CommonResponse {
            status: 99,
            ..Default::default()
        },
        CommonResponse {
            body_mutation: Some(BodyMutation { mutation: None }),
            ..Default::default()
        },
    ];
    for (index, common) in cases.into_iter().enumerate() {
        let mut log = PluginLog::new("ExtProc");
        let result = ext_proc
            .apply_request_common_response(&mut session, &mut log, None, common, index != 0)
            .await;
        assert!(matches!(
            result,
            Err(PluginRunningResult::ErrResponse { status: 500, .. })
        ));
    }
}

#[tokio::test]
async fn response_header_continue_and_replace_uses_failure_policy() {
    let ext_proc = ExtProc::build(&test_config(true)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session
        .expect_record_outcome()
        .withf(|outcome, value| matches!(outcome, DyeOutcome::FailOpen) && value == "bad-verdict")
        .times(1)
        .return_const(());
    let response = CommonResponse {
        status: ResponseStatus::ContinueAndReplace as i32,
        ..Default::default()
    };

    let mut log = PluginLog::new("ExtProc");
    assert!(matches!(
        ext_proc.apply_response_headers_response(&mut session, &mut log, response),
        PluginRunningResult::GoodNext
    ));
}

#[tokio::test]
async fn request_body_mutation_failure_replaces_final_success_summary_per_policy() {
    use crate::request_body::BodyReadError;
    use edgion_common::ext_proc::proto::{body_mutation, BodyMutation, CommonResponse};

    for (failure_mode_allow, expected_outcome) in [(true, "fail-open"), (false, "fail-close")] {
        let ext_proc =
            ExtProc::build(&test_config(failure_mode_allow)).expect("client build must not touch the network");
        let owner = AttachedExtProc::test_lazy();
        owner.mark_terminal("success", "normal-eos");
        let mut session = MockPluginSession::new();
        session
            .expect_overwrite_request_body()
            .returning(|_| Err(BodyReadError::BufferLimitExceeded { limit: 4 }));
        session
            .expect_record_outcome()
            .withf(move |outcome, value| {
                matches!(outcome, DyeOutcome::FailOpen) == failure_mode_allow && value == "body-mutation-failed"
            })
            .times(1)
            .return_const(());
        let response = CommonResponse {
            body_mutation: Some(BodyMutation {
                mutation: Some(body_mutation::Mutation::Body(b"oversized".to_vec())),
            }),
            ..Default::default()
        };

        let result = ext_proc
            .apply_request_common_response(
                &mut session,
                &mut PluginLog::new("ExtProc"),
                Some(&owner),
                response,
                true,
            )
            .await;
        assert_eq!(owner.test_state(), (expected_outcome, "request-stage-failure", true));
        assert_eq!(
            matches!(&result, Err(PluginRunningResult::GoodNext)),
            failure_mode_allow
        );
        assert_eq!(
            matches!(
                &result,
                Err(PluginRunningResult::ErrResponse {
                    status: 500,
                    body: None
                })
            ),
            !failure_mode_allow
        );
    }
}

#[tokio::test]
async fn request_body_mutation_failure_deactivates_pending_response_per_policy() {
    use crate::request_body::BodyReadError;
    use edgion_common::ext_proc::proto::{
        body_mutation, BodyMutation, CommonResponse, HeaderAppendAction, HeaderMutation, HeaderValue, HeaderValueOption,
    };

    for (failure_mode_allow, expected_outcome) in [(true, "fail-open"), (false, "fail-close")] {
        let mut config = test_config(failure_mode_allow);
        config.processing_mode.response_header_mode = HeaderSendMode::Send;
        let ext_proc = ExtProc::build(&config).expect("client build must not touch the network");
        let owner = Arc::new(AttachedExtProc::new(
            ext_proc.client.clone(),
            config.processing_mode.clone(),
            ext_proc.allow_mode_override,
            Arc::clone(&ext_proc.allowed_override_modes),
        ));
        let mut request_session = MockPluginSession::new();
        request_session
            .expect_overwrite_request_body()
            .returning(|_| Err(BodyReadError::BufferLimitExceeded { limit: 4 }));
        request_session.expect_set_request_header_value().never();
        request_session
            .expect_record_outcome()
            .withf(move |outcome, value| {
                matches!(outcome, DyeOutcome::FailOpen) == failure_mode_allow && value == "body-mutation-failed"
            })
            .times(1)
            .return_const(());
        let response = CommonResponse {
            body_mutation: Some(BodyMutation {
                mutation: Some(body_mutation::Mutation::Body(b"oversized".to_vec())),
            }),
            header_mutation: Some(HeaderMutation {
                set_headers: vec![HeaderValueOption {
                    header: Some(HeaderValue {
                        key: "x-must-not-apply".to_string(),
                        value: "after-failed-body".to_string(),
                        raw_value: Vec::new(),
                    }),
                    append_action: HeaderAppendAction::OverwriteIfExistsOrAdd as i32,
                    keep_empty_value: false,
                }],
                remove_headers: Vec::new(),
            }),
            ..Default::default()
        };

        let result = ext_proc
            .apply_request_common_response(
                &mut request_session,
                &mut PluginLog::new("ExtProc"),
                Some(owner.as_ref()),
                response,
                true,
            )
            .await;
        assert_eq!(owner.test_state(), (expected_outcome, "request-stage-failure", true));
        assert_eq!(
            matches!(&result, Err(PluginRunningResult::GoodNext)),
            failure_mode_allow
        );
        assert_eq!(
            matches!(
                &result,
                Err(PluginRunningResult::ErrResponse {
                    status: 500,
                    body: None
                })
            ),
            !failure_mode_allow
        );

        let mut response_session = MockPluginSession::new();
        response_session
            .expect_attached_ext_proc()
            .times(1)
            .return_const(Some(Arc::clone(&owner)));
        let response_result = ext_proc
            .run_upstream_response(&mut response_session, &mut PluginLog::new("ExtProc"))
            .await;
        assert!(matches!(response_result, PluginRunningResult::GoodNext));
    }
}

/// `fail_mode` is the single choke point both `run_request` and
/// `run_upstream_response` route through on a transport error or a
/// malformed/wrong-phase verdict. Fail-open arm: records `FailOpen` with
/// the kebab-cased `reason` as cause, then continues (`GoodNext`).
#[tokio::test]
async fn fail_mode_fail_open_records_outcome() {
    let ext_proc = ExtProc::build(&test_config(true)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session
        .expect_record_outcome()
        .withf(|outcome, value| matches!(outcome, DyeOutcome::FailOpen) && value == "unreachable")
        .times(1)
        .return_const(());

    let mut log = PluginLog::new("ExtProc");
    let result = ext_proc.fail_mode(&mut session, &mut log, "unreachable", Some("deadline exceeded"));
    assert!(matches!(result, PluginRunningResult::GoodNext));
}

/// Fail-close arm: records `FailClose`, then returns `ErrResponse` (a
/// value the runtime writes AFTER this call returns — record_outcome is
/// therefore always ordered before that write by construction, since it
/// executes before `fail_mode`'s own `return`).
#[tokio::test]
async fn fail_mode_fail_close_records_outcome() {
    let ext_proc = ExtProc::build(&test_config(false)).expect("client build must not touch the network");
    let mut session = MockPluginSession::new();
    session
        .expect_record_outcome()
        .withf(|outcome, value| matches!(outcome, DyeOutcome::FailClose) && value == "bad-verdict")
        .times(1)
        .return_const(());

    let mut log = PluginLog::new("ExtProc");
    let result = ext_proc.fail_mode(&mut session, &mut log, "bad verdict", None);
    assert!(matches!(result, PluginRunningResult::ErrResponse { status: 500, .. }));
}

/// Exercise buffered orchestration with the real owner/client state machines,
/// without a network transport or an eager queue of processor verdicts.
mod buffered_request {
    use super::super::super::client::ExtProcStream;
    use super::*;
    use crate::request_body::BodyReadError;
    use edgion_common::ext_proc::proto::{BodyResponse, HeaderMutation, HttpStatus};
    use tokio::sync::mpsc;

    struct Harness {
        plugin: ExtProc,
        session: MockPluginSession,
        owner: Arc<Mutex<Option<Arc<AttachedExtProc>>>>,
        requests: mpsc::Receiver<ProcessingRequest>,
        responses: mpsc::Sender<Result<ProcessingResponse, tonic::Status>>,
    }

    fn config(failure_mode_allow: bool) -> ExtProcConfig {
        let mut config = test_config(failure_mode_allow);
        config.processing_mode.request_body_mode = BodySendMode::Buffered;
        config.processing_mode.response_header_mode = HeaderSendMode::Skip;
        config
    }

    fn harness(config: &ExtProcConfig, body: Result<Bytes, BodyReadError>) -> Harness {
        let plugin = ExtProc::build(config).unwrap();
        let (stream, requests, responses) = ExtProcStream::test_channel(std::time::Duration::from_secs(2));
        let owner = Arc::new(Mutex::new(None));
        let captured = Arc::clone(&owner);
        let mut stream = Some(stream);
        let mut session = MockPluginSession::new();
        session
            .expect_install_attached_ext_proc()
            .times(1)
            .returning(move |identity, attached, reserve_framing| {
                assert_eq!(identity, "test/requestPlugins/#0");
                assert!(!reserve_framing);
                attached.install_test_stream(stream.take().unwrap());
                *captured.lock() = Some(attached);
                true
            });
        let body_available = body.is_ok();
        let mut phase_order = mockall::Sequence::new();
        if config.processing_mode.request_body_mode.is_buffered() {
            let mut body = Some(body);
            session
                .expect_read_request_body()
                .times(1)
                .in_sequence(&mut phase_order)
                .returning(move |limit| {
                    assert_eq!(limit, None);
                    body.take().unwrap()
                });
        } else {
            session.expect_read_request_body().never();
        }
        if config.processing_mode.request_header_mode.is_send() && body_available {
            session
                .expect_get_method()
                .times(1)
                .in_sequence(&mut phase_order)
                .return_const("POST".to_string());
            session.expect_get_uri().return_const("/buffered".to_string());
            session.expect_request_header_map().return_const(http::HeaderMap::new());
        }
        Harness {
            plugin,
            session,
            owner,
            requests,
            responses,
        }
    }

    fn headers(common: Option<CommonResponse>, mode_override: Option<WireProcessingMode>) -> ProcessingResponse {
        ProcessingResponse {
            response: Some(processing_response::Response::RequestHeaders(HeadersResponse {
                response: common,
            })),
            mode_override,
        }
    }

    async fn request_headers(requests: &mut mpsc::Receiver<ProcessingRequest>, eos: bool) {
        let message = requests.recv().await.unwrap();
        let Some(processing_request::Request::RequestHeaders(headers)) = message.request else {
            panic!("expected request headers");
        };
        assert_eq!(headers.end_of_stream, eos);
        assert!(matches!(requests.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    }

    fn attached(h: &Harness) -> Arc<AttachedExtProc> {
        Arc::clone(h.owner.lock().as_ref().unwrap())
    }

    fn expect_failure(session: &mut MockPluginSession, allow: bool, cause: &'static str) {
        session
            .expect_record_outcome()
            .times(1)
            .withf(move |outcome, value| matches!(outcome, DyeOutcome::FailOpen) == allow && value == cause)
            .return_const(());
    }

    fn assert_policy(result: PluginRunningResult, allow: bool) {
        if allow {
            assert!(matches!(result, PluginRunningResult::GoodNext));
        } else {
            assert!(matches!(
                result,
                PluginRunningResult::ErrResponse {
                    status: 500,
                    body: None
                }
            ));
        }
    }

    fn expect_response(session: &mut MockPluginSession, owner: Arc<Mutex<Option<Arc<AttachedExtProc>>>>) {
        session
            .expect_attached_ext_proc()
            .times(1)
            .returning(move |_| owner.lock().clone());
        session
            .expect_upstream_response_headers_end_stream()
            .return_const(Some(true));
        session.expect_get_response_status().return_const(Some(200));
        session
            .expect_response_header_map()
            .return_const(http::HeaderMap::new());
    }

    async fn response_headers(
        requests: &mut mpsc::Receiver<ProcessingRequest>,
        responses: mpsc::Sender<Result<ProcessingResponse, tonic::Status>>,
    ) {
        let message = requests.recv().await.unwrap();
        assert!(matches!(
            message.request,
            Some(processing_request::Request::ResponseHeaders(HttpHeaders {
                end_of_stream: true,
                ..
            }))
        ));
        assert!(
            requests.recv().await.is_none(),
            "last response header did not half-close before verdict"
        );
        responses
            .send(Ok(ProcessingResponse {
                response: Some(processing_response::Response::ResponseHeaders(HeadersResponse {
                    response: Some(CommonResponse::default()),
                })),
                mode_override: None,
            }))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn continued_body_preserves_capture_and_final_eof_for_send_skip_and_empty() {
        for (send_headers, bytes) in [
            (true, &b"captured-original"[..]),
            (true, &b""[..]),
            (false, &b"captured-original"[..]),
        ] {
            let mut config = config(false);
            if !send_headers {
                config.processing_mode.request_header_mode = HeaderSendMode::Skip;
            }
            let mut h = harness(&config, Ok(Bytes::copy_from_slice(bytes)));
            let actor = async {
                if send_headers {
                    request_headers(&mut h.requests, false).await;
                    h.responses.send(Ok(headers(None, None))).await.unwrap();
                }
                let message = h.requests.recv().await.unwrap();
                let Some(processing_request::Request::RequestBody(body)) = message.request else {
                    panic!("expected buffered body");
                };
                assert_eq!(body.body, bytes);
                assert!(body.end_of_stream);
                assert!(
                    h.requests.recv().await.is_none(),
                    "body was not half-closed before verdict"
                );
                h.responses
                    .send(Ok(ProcessingResponse {
                        response: Some(processing_response::Response::RequestBody(BodyResponse::default())),
                        mode_override: None,
                    }))
                    .await
                    .unwrap();
                drop(h.responses);
            };
            let (result, ()) = tokio::join!(
                async {
                    h.plugin
                        .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                        .await
                },
                actor
            );
            assert!(matches!(result, PluginRunningResult::GoodNext));
            assert_eq!(
                h.owner.lock().as_ref().unwrap().test_state(),
                ("success", "normal-eos", true)
            );
            assert!(h.requests.is_closed());
        }
    }

    #[tokio::test]
    async fn header_only_preserves_header_eos_and_half_close() {
        let mut config = config(false);
        config.processing_mode.request_body_mode = BodySendMode::None;
        let mut h = harness(&config, Ok(Bytes::new()));
        let actor = async {
            let message = h.requests.recv().await.unwrap();
            assert!(matches!(
                message.request,
                Some(processing_request::Request::RequestHeaders(HttpHeaders {
                    end_of_stream: true,
                    ..
                }))
            ));
            assert!(h.requests.recv().await.is_none());
            h.responses
                .send(Ok(headers(Some(CommonResponse::default()), None)))
                .await
                .unwrap();
            drop(h.responses);
        };
        let (result, ()) = tokio::join!(
            async {
                h.plugin
                    .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                    .await
            },
            actor
        );
        assert!(matches!(result, PluginRunningResult::GoodNext));
    }

    #[tokio::test]
    async fn none_reduction_closes_or_retains_the_same_owner_for_response() {
        for future_response in [false, true] {
            let mut config = config(false);
            config.allow_mode_override = true;
            if future_response {
                config.processing_mode.response_header_mode = HeaderSendMode::Send;
            }
            config.allowed_override_modes = vec![terminal_reduction(&config.processing_mode)];
            let mut h = harness(&config, Ok(Bytes::from_static(b"must-not-send")));
            if future_response {
                expect_response(&mut h.session, Arc::clone(&h.owner));
            }
            let actor = async {
                request_headers(&mut h.requests, false).await;
                h.responses
                    .send(Ok(headers(
                        Some(CommonResponse::default()),
                        Some(wire_terminal_reduction(config.processing_mode.response_header_mode)),
                    )))
                    .await
                    .unwrap();
                if future_response {
                    response_headers(&mut h.requests, h.responses).await;
                } else {
                    assert!(h.requests.recv().await.is_none());
                    drop(h.responses);
                }
            };
            let run = async {
                assert!(matches!(
                    h.plugin
                        .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                        .await,
                    PluginRunningResult::GoodNext
                ));
                if future_response {
                    assert!(!h.owner.lock().as_ref().unwrap().is_terminal());
                    assert!(matches!(
                        h.plugin
                            .run_upstream_response(&mut h.session, &mut PluginLog::new("ExtProc"))
                            .await,
                        PluginRunningResult::GoodNext
                    ));
                }
            };
            tokio::join!(run, actor);
            assert!(h.owner.lock().as_ref().unwrap().is_terminal());
            assert!(h.requests.is_closed());
        }
    }

    fn replacement() -> CommonResponse {
        CommonResponse {
            status: ResponseStatus::ContinueAndReplace as i32,
            body_mutation: Some(edgion_common::ext_proc::proto::BodyMutation {
                mutation: Some(body_mutation::Mutation::Body(b"replacement".to_vec())),
            }),
            header_mutation: Some(HeaderMutation {
                remove_headers: vec!["x-prior".to_string()],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn replacement_publishes_before_headers_and_stops_original_body() {
        for future_response in [false, true] {
            let mut config = config(false);
            if future_response {
                config.processing_mode.response_header_mode = HeaderSendMode::Send;
            }
            let mut h = harness(&config, Ok(Bytes::from_static(b"original")));
            let mut order = mockall::Sequence::new();
            h.session
                .expect_overwrite_request_body()
                .times(1)
                .in_sequence(&mut order)
                .withf(|bytes| bytes.as_ref() == b"replacement")
                .returning(|_| Ok(()));
            h.session
                .expect_remove_request_header()
                .times(1)
                .in_sequence(&mut order)
                .withf(|name| name == "x-prior")
                .returning(|_| Ok(()));
            if future_response {
                expect_response(&mut h.session, Arc::clone(&h.owner));
            }
            let actor = async {
                request_headers(&mut h.requests, false).await;
                h.responses.send(Ok(headers(Some(replacement()), None))).await.unwrap();
                if future_response {
                    response_headers(&mut h.requests, h.responses).await;
                } else {
                    assert!(h.requests.recv().await.is_none());
                    drop(h.responses);
                }
            };
            let run = async {
                assert!(matches!(
                    h.plugin
                        .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                        .await,
                    PluginRunningResult::GoodNext
                ));
                if future_response {
                    assert!(matches!(
                        h.plugin
                            .run_upstream_response(&mut h.session, &mut PluginLog::new("ExtProc"))
                            .await,
                        PluginRunningResult::GoodNext
                    ));
                }
            };
            tokio::join!(run, actor);
            assert!(h.requests.is_closed());
        }
    }

    #[tokio::test]
    async fn immediate_preserves_opaque_reply_or_clean_suppression_without_body() {
        for suppress in [false, true] {
            let mut config = config(false);
            config.disable_immediate_response = suppress;
            let mut h = harness(&config, Ok(Bytes::from_static(b"private-original")));
            h.session.expect_is_grpc_request().return_const(false);
            let actor = async {
                request_headers(&mut h.requests, false).await;
                h.responses
                    .send(Ok(ProcessingResponse {
                        response: Some(processing_response::Response::ImmediateResponse(ImmediateResponse {
                            status: Some(HttpStatus { code: 403 }),
                            body: vec![0xff, 0, b'x'],
                            ..Default::default()
                        })),
                        mode_override: None,
                    }))
                    .await
                    .unwrap();
                assert!(h.requests.recv().await.is_none());
                drop(h.responses);
            };
            let (result, ()) = tokio::join!(
                async {
                    h.plugin
                        .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                        .await
                },
                actor
            );
            if suppress {
                assert!(matches!(result, PluginRunningResult::GoodNext));
            } else {
                assert!(
                    matches!(result, PluginRunningResult::ErrResponse { status: 403, body: Some(ref bytes) } if bytes.as_ref() == [0xff, 0, b'x'])
                );
            }
            assert!(h.requests.is_closed());
        }
    }

    #[tokio::test]
    async fn invalid_header_or_dependency_verdict_terminalizes_before_body_per_policy() {
        for allow in [false, true] {
            let cases = [
                Ok(ProcessingResponse::default()),
                Ok(headers(
                    Some(CommonResponse {
                        status: 99,
                        ..Default::default()
                    }),
                    None,
                )),
                Ok(headers(
                    Some(CommonResponse::default()),
                    Some(WireProcessingMode {
                        response_header_mode: 99,
                        ..Default::default()
                    }),
                )),
                Ok(ProcessingResponse {
                    response: Some(processing_response::Response::RequestBody(BodyResponse::default())),
                    mode_override: None,
                }),
                Err(tonic::Status::unavailable("dependency failed")),
            ];
            for verdict in cases {
                let cause = if verdict.is_err() { "unreachable" } else { "bad-verdict" };
                let mut config = config(allow);
                config.allow_mode_override = true;
                config.allowed_override_modes = vec![terminal_reduction(&config.processing_mode)];
                let mut h = harness(&config, Ok(Bytes::from_static(b"must-not-send")));
                expect_failure(&mut h.session, allow, cause);
                h.session.expect_remove_request_header().never();
                h.session.expect_overwrite_request_body().never();
                let actor = async {
                    request_headers(&mut h.requests, false).await;
                    h.responses.send(verdict).await.unwrap();
                    assert!(h.requests.recv().await.is_none());
                };
                let (result, ()) = tokio::join!(
                    async {
                        h.plugin
                            .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                            .await
                    },
                    actor
                );
                assert_policy(result, allow);
                assert!(h.owner.lock().as_ref().unwrap().is_terminal());
                assert!(h.requests.is_closed());
            }
        }
    }

    #[tokio::test]
    async fn early_read_failure_sends_no_phase_per_policy() {
        for allow in [false, true] {
            let mut h = harness(&config(allow), Err(BodyReadError::BufferLimitExceeded { limit: 4 }));
            // No header accessor is invoked because materialization fails first.
            h.session.expect_get_method().never();
            expect_failure(&mut h.session, allow, "body-unavailable");
            let result = h
                .plugin
                .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                .await;
            assert_policy(result, allow);
            assert!(h.requests.recv().await.is_none());
            assert!(h.responses.is_closed());
        }
    }

    #[tokio::test]
    async fn publication_failure_skips_headers_body_and_response_per_policy() {
        for allow in [false, true] {
            let mut config = config(allow);
            config.processing_mode.response_header_mode = HeaderSendMode::Send;
            let mut h = harness(&config, Ok(Bytes::from_static(b"original")));
            h.session
                .expect_overwrite_request_body()
                .times(1)
                .returning(|_| Err(BodyReadError::BufferLimitExceeded { limit: 4 }));
            h.session.expect_remove_request_header().never();
            expect_failure(&mut h.session, allow, "body-mutation-failed");
            let slot = Arc::clone(&h.owner);
            h.session
                .expect_attached_ext_proc()
                .returning(move |_| slot.lock().clone());
            h.session.expect_upstream_response_headers_end_stream().never();
            let actor = async {
                request_headers(&mut h.requests, false).await;
                h.responses.send(Ok(headers(Some(replacement()), None))).await.unwrap();
                assert!(h.requests.recv().await.is_none());
            };
            let (result, ()) = tokio::join!(
                async {
                    h.plugin
                        .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                        .await
                },
                actor
            );
            assert_policy(result, allow);
            let owner = h.owner.lock().as_ref().unwrap().clone();
            assert_eq!(
                owner.test_state(),
                (
                    if allow { "fail-open" } else { "fail-close" },
                    "request-stage-failure",
                    true
                )
            );
            assert!(matches!(
                h.plugin
                    .run_upstream_response(&mut h.session, &mut PluginLog::new("ExtProc"))
                    .await,
                PluginRunningResult::GoodNext
            ));
            assert!(h.requests.is_closed());
        }
    }

    #[tokio::test]
    async fn cancelled_headers_drop_stream_without_body_or_replay() {
        let mut h = harness(&config(false), Ok(Bytes::from_static(b"original")));
        let mut log = PluginLog::new("ExtProc");
        let mut run = Box::pin(h.plugin.run_request(&mut h.session, &mut log));
        tokio::select! {
            result = &mut run => panic!("headers verdict should be pending: {result:?}"),
            message = h.requests.recv() => assert!(matches!(message.unwrap().request, Some(processing_request::Request::RequestHeaders(_)))),
        }
        drop(run);
        assert!(h.requests.recv().await.is_none());
        assert!(h.responses.is_closed());
        let owner = attached(&h);
        assert!(owner.is_terminal());
        let status = owner
            .exchange(
                ProcessingRequest {
                    request: Some(processing_request::Request::RequestBody(HttpBody::default())),
                },
                true,
            )
            .await
            .unwrap_err();
        assert_eq!(status.code(), tonic::Code::Aborted);
    }

    fn header_mutation_verdict(set: usize, remove: usize) -> CommonResponse {
        CommonResponse {
            header_mutation: Some(op_count_mutation(set, remove)),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn request_header_operation_cap_applies_at_limit_and_rejects_one_more_per_policy() {
        // (failure_mode_allow, set entries, remove entries)
        for (allow, set, remove) in [
            (false, OP_CAP + 1, 0),
            (true, OP_CAP + 1, 0),
            (true, OP_CAP + 1, LONG_REMOVE),
            (false, OP_CAP, LONG_REMOVE),
            (true, 0, LONG_REMOVE),
        ] {
            let accepted = set <= OP_CAP;
            let mut config = config(allow);
            config.processing_mode.request_body_mode = BodySendMode::None;
            let mut h = harness(&config, Ok(Bytes::new()));
            if accepted {
                h.session.expect_record_outcome().never();
                h.session
                    .expect_set_request_header_value()
                    .times(set)
                    .returning(|_, _| Ok(()));
                h.session
                    .expect_remove_request_header()
                    .times(remove)
                    .returning(|_| Ok(()));
            } else {
                expect_failure(&mut h.session, allow, "bad-verdict");
                h.session.expect_set_request_header_value().never();
                h.session.expect_append_request_header_value().never();
                h.session.expect_remove_request_header().never();
            }
            let actor = async {
                let message = h.requests.recv().await.unwrap();
                assert!(matches!(
                    message.request,
                    Some(processing_request::Request::RequestHeaders(HttpHeaders {
                        end_of_stream: true,
                        ..
                    }))
                ));
                assert!(h.requests.recv().await.is_none());
                h.responses
                    .send(Ok(headers(Some(header_mutation_verdict(set, remove)), None)))
                    .await
                    .unwrap();
                drop(h.responses);
            };
            let mut log = PluginLog::new("ExtProc");
            let (result, ()) = tokio::join!(h.plugin.run_request(&mut h.session, &mut log), actor);
            if accepted {
                assert_eq!(result, PluginRunningResult::GoodNext);
                assert!(!log.contains(OP_LIMIT_DETAIL));
            } else {
                assert_policy(result, allow);
                assert_eq!(
                    h.owner.lock().as_ref().unwrap().test_state(),
                    (if allow { "fail-open" } else { "fail-close" }, "bad-verdict", true)
                );
                assert!(log.contains(OP_LIMIT_DETAIL));
            }
            assert!(h.requests.is_closed());
        }
    }

    #[tokio::test]
    async fn response_header_operation_cap_applies_at_limit_and_rejects_one_more_per_policy() {
        for (allow, set, remove) in [
            (false, OP_CAP + 1, 0),
            (true, OP_CAP + 1, 0),
            (true, OP_CAP + 1, LONG_REMOVE),
            (false, OP_CAP, LONG_REMOVE),
            (true, 0, LONG_REMOVE),
        ] {
            let accepted = set <= OP_CAP;
            let mut config = config(allow);
            config.processing_mode.request_header_mode = HeaderSendMode::Skip;
            config.processing_mode.request_body_mode = BodySendMode::None;
            config.processing_mode.response_header_mode = HeaderSendMode::Send;
            let mut h = harness(&config, Ok(Bytes::new()));
            expect_response(&mut h.session, Arc::clone(&h.owner));
            if accepted {
                h.session.expect_record_outcome().never();
                h.session
                    .expect_set_response_header_value()
                    .times(set)
                    .returning(|_, _| Ok(()));
                h.session
                    .expect_remove_response_header()
                    .times(remove)
                    .returning(|_| Ok(()));
            } else {
                expect_failure(&mut h.session, allow, "bad-verdict");
                h.session.expect_set_response_header_value().never();
                h.session.expect_append_response_header_value().never();
                h.session.expect_remove_response_header().never();
            }
            assert_eq!(
                h.plugin
                    .run_request(&mut h.session, &mut PluginLog::new("ExtProc"))
                    .await,
                PluginRunningResult::GoodNext
            );
            let actor = async {
                let message = h.requests.recv().await.unwrap();
                assert!(matches!(
                    message.request,
                    Some(processing_request::Request::ResponseHeaders(HttpHeaders {
                        end_of_stream: true,
                        ..
                    }))
                ));
                assert!(h.requests.recv().await.is_none());
                h.responses
                    .send(Ok(ProcessingResponse {
                        response: Some(processing_response::Response::ResponseHeaders(HeadersResponse {
                            response: Some(header_mutation_verdict(set, remove)),
                        })),
                        mode_override: None,
                    }))
                    .await
                    .unwrap();
                drop(h.responses);
            };
            let mut log = PluginLog::new("ExtProc");
            let (result, ()) = tokio::join!(h.plugin.run_upstream_response(&mut h.session, &mut log), actor);
            if accepted {
                assert_eq!(result, PluginRunningResult::GoodNext);
                assert!(!log.contains(OP_LIMIT_DETAIL));
            } else {
                assert_policy(result, allow);
                assert_eq!(
                    h.owner.lock().as_ref().unwrap().test_state(),
                    (
                        if allow { "fail-open" } else { "fail-close" },
                        "response-header-invalid-verdict",
                        true
                    )
                );
                assert!(log.contains(OP_LIMIT_DETAIL));
            }
            assert!(h.requests.is_closed());
        }
    }
}

#[tokio::test]
async fn request_body_capacity_exhaustion_overrides_failure_mode_allow() {
    use crate::request_body::BodyReadError;
    use edgion_common::ext_proc::proto::{body_mutation, BodyMutation, CommonResponse};

    let ext_proc = ExtProc::build(&test_config(true)).unwrap();
    let owner = AttachedExtProc::test_lazy();
    let mut session = MockPluginSession::new();
    session
        .expect_overwrite_request_body()
        .returning(|_| Err(BodyReadError::CapacityExceeded));
    session
        .expect_record_error()
        .withf(|code| *code == EdgionErrorCode::BodyCaptureCapacityExceeded)
        .times(1)
        .return_const(());
    let response = CommonResponse {
        body_mutation: Some(BodyMutation {
            mutation: Some(body_mutation::Mutation::Body(b"body".to_vec())),
        }),
        ..Default::default()
    };
    let result = ext_proc
        .apply_request_common_response(
            &mut session,
            &mut PluginLog::new("ExtProc"),
            Some(&owner),
            response,
            true,
        )
        .await;
    assert_eq!(
        result,
        Err(PluginRunningResult::ErrResponse {
            status: 503,
            body: None
        })
    );
    assert_eq!(owner.test_state(), ("fail-close", "body-capacity-exhausted", true));
}

const OP_CAP: usize = mutation::HEADER_MUTATION_SET_CAP;
const OP_LIMIT_DETAIL: &str = "too many set headers";
/// A removal list well beyond the set cap: removals are never capped.
const LONG_REMOVE: usize = 4 * OP_CAP;

/// A processor header mutation with `set` distinct overwrite entries and
/// `remove` distinct removals.
fn op_count_mutation(set: usize, remove: usize) -> edgion_common::ext_proc::proto::HeaderMutation {
    use edgion_common::ext_proc::proto::{HeaderAppendAction, HeaderMutation, HeaderValue, HeaderValueOption};

    HeaderMutation {
        set_headers: (0..set)
            .map(|index| HeaderValueOption {
                header: Some(HeaderValue {
                    key: format!("x-op-{index}"),
                    value: "v".to_string(),
                    raw_value: Vec::new(),
                }),
                append_action: HeaderAppendAction::OverwriteIfExistsOrAdd as i32,
                keep_empty_value: false,
            })
            .collect(),
        remove_headers: (0..remove).map(|index| format!("x-rm-{index}")).collect(),
    }
}

fn op_count_immediate(set: usize, remove: usize) -> ImmediateResponse {
    ImmediateResponse {
        status: Some(edgion_common::ext_proc::proto::HttpStatus { code: 403 }),
        headers: Some(op_count_mutation(set, remove)),
        ..Default::default()
    }
}

fn expect_bad_verdict_outcome(session: &mut MockPluginSession, failure_mode_allow: bool, times: usize) {
    session
        .expect_record_outcome()
        .withf(move |outcome, value| {
            matches!(outcome, DyeOutcome::FailOpen) == failure_mode_allow && value == "bad-verdict"
        })
        .times(times)
        .return_const(());
}

fn assert_failure_policy(result: &PluginRunningResult, failure_mode_allow: bool) {
    if failure_mode_allow {
        assert_eq!(result, &PluginRunningResult::GoodNext);
    } else {
        assert_eq!(
            result,
            &PluginRunningResult::ErrResponse {
                status: 500,
                body: None
            }
        );
    }
}

#[tokio::test]
async fn request_header_mutation_over_operation_cap_follows_bad_verdict_policy() {
    use edgion_common::ext_proc::proto::{body_mutation, BodyMutation};

    for (failure_mode_allow, expected_outcome) in [(true, "fail-open"), (false, "fail-close")] {
        let ext_proc = ExtProc::build(&test_config(failure_mode_allow)).expect("build must not dial");
        // `false` is the request-headers phase, `true` the buffered request-body phase.
        for apply_body_mutation in [false, true] {
            for (set, remove) in [(OP_CAP + 1, 0), (OP_CAP + 1, LONG_REMOVE)] {
                let owner = AttachedExtProc::test_lazy();
                let mut session = MockPluginSession::new();
                expect_bad_verdict_outcome(&mut session, failure_mode_allow, 1);
                session.expect_set_request_header_value().never();
                session.expect_append_request_header_value().never();
                session.expect_remove_request_header().never();
                session.expect_overwrite_request_body().never();
                let common = CommonResponse {
                    header_mutation: Some(op_count_mutation(set, remove)),
                    body_mutation: apply_body_mutation.then(|| BodyMutation {
                        mutation: Some(body_mutation::Mutation::Body(b"must-not-apply".to_vec())),
                    }),
                    ..Default::default()
                };
                let mut log = PluginLog::new("ExtProc");
                let result = ext_proc
                    .apply_request_common_response(&mut session, &mut log, Some(&owner), common, apply_body_mutation)
                    .await
                    .expect_err("an oversized mutation must be rejected");
                assert_failure_policy(&result, failure_mode_allow);
                assert_eq!(owner.test_state(), (expected_outcome, "bad-verdict", true));
                assert!(log.contains(OP_LIMIT_DETAIL));
            }
        }
    }
}

#[tokio::test]
async fn request_header_mutation_at_operation_cap_applies() {
    let ext_proc = ExtProc::build(&test_config(false)).expect("build must not dial");
    for apply_body_mutation in [false, true] {
        let mut session = MockPluginSession::new();
        session.expect_record_outcome().never();
        session
            .expect_set_request_header_value()
            .times(OP_CAP)
            .returning(|_, _| Ok(()));
        session
            .expect_remove_request_header()
            .times(LONG_REMOVE)
            .returning(|_| Ok(()));
        let common = CommonResponse {
            clear_route_cache: true,
            header_mutation: Some(op_count_mutation(OP_CAP, LONG_REMOVE)),
            ..Default::default()
        };
        let mut log = PluginLog::new("ExtProc");
        assert_eq!(
            ext_proc
                .apply_request_common_response(&mut session, &mut log, None, common, apply_body_mutation)
                .await,
            Ok(())
        );
        assert!(!log.contains(OP_LIMIT_DETAIL));
    }
}

#[tokio::test]
async fn response_header_mutation_over_operation_cap_follows_bad_verdict_policy() {
    for failure_mode_allow in [true, false] {
        let ext_proc = ExtProc::build(&test_config(failure_mode_allow)).expect("build must not dial");
        for (set, remove) in [(OP_CAP + 1, 0), (OP_CAP + 1, LONG_REMOVE)] {
            let mut session = MockPluginSession::new();
            expect_bad_verdict_outcome(&mut session, failure_mode_allow, 1);
            session.expect_set_response_header_value().never();
            session.expect_append_response_header_value().never();
            session.expect_remove_response_header().never();
            session.expect_has_response_header().never();
            let common = CommonResponse {
                header_mutation: Some(op_count_mutation(set, remove)),
                ..Default::default()
            };
            let mut log = PluginLog::new("ExtProc");
            let result = ext_proc.apply_response_headers_response(&mut session, &mut log, common);
            assert_failure_policy(&result, failure_mode_allow);
            assert!(log.contains(OP_LIMIT_DETAIL));
        }
    }
}

#[tokio::test]
async fn response_header_mutation_at_operation_cap_applies() {
    let ext_proc = ExtProc::build(&test_config(false)).expect("build must not dial");
    let mut session = MockPluginSession::new();
    session.expect_record_outcome().never();
    session
        .expect_set_response_header_value()
        .times(OP_CAP)
        .returning(|_, _| Ok(()));
    session
        .expect_remove_response_header()
        .times(LONG_REMOVE)
        .returning(|_| Ok(()));
    let common = CommonResponse {
        clear_route_cache: true,
        header_mutation: Some(op_count_mutation(OP_CAP, LONG_REMOVE)),
        ..Default::default()
    };
    let mut log = PluginLog::new("ExtProc");
    assert_eq!(
        ext_proc.apply_response_headers_response(&mut session, &mut log, common),
        PluginRunningResult::GoodNext
    );
}

#[tokio::test]
async fn header_verdict_over_operation_cap_is_rejected_before_mode_override() {
    let mut config = test_config(false);
    config.mutation_rules = serde_json::from_str(r#"{"deny":["X-RM-*"],"onViolation":"Error"}"#).unwrap();
    config.processing_mode.response_header_mode = HeaderSendMode::Send;
    // A pending response-trailer phase gives both header phases a reduction to apply.
    config.processing_mode.response_trailer_mode = HeaderSendMode::Send;
    config.allow_mode_override = true;
    config.allowed_override_modes = vec![terminal_reduction(&config.processing_mode)];
    let ext_proc = ExtProc::build(&config).expect("build must not dial");
    let reduction = wire_terminal_reduction(config.processing_mode.response_header_mode);
    for request_phase in [true, false] {
        let mut unknown = op_count_mutation(2, 0);
        unknown.set_headers[1].append_action = 99;
        for (headers, rejection) in [
            (op_count_mutation(OP_CAP + 1, 0), Some(OP_LIMIT_DETAIL)),
            (op_count_mutation(OP_CAP, 0), None),
            (op_count_mutation(1, 1), Some("header mutation denied")),
            (unknown, Some("invalid header append action")),
        ] {
            let owner = AttachedExtProc::new(
                ext_proc.client.clone(),
                config.processing_mode.clone(),
                true,
                Arc::clone(&ext_proc.allowed_override_modes),
            );
            let before = owner.effective_mode().unwrap();
            let mut common = CommonResponse {
                header_mutation: Some(headers),
                ..Default::default()
            };
            let result = if request_phase {
                validate_request_header_verdict(&owner, &mut common, &ext_proc.rules, false, Some(&reduction))
            } else {
                validate_response_header_verdict(&owner, &mut common, &ext_proc.rules, Some(&reduction))
            };
            if let Some(reason) = rejection {
                assert_eq!(result.err(), Some(reason));
                assert_eq!(owner.effective_mode().unwrap(), before);
            } else {
                // Control: the same override applies once the mutation is within the cap.
                assert_ne!(result.expect("a mutation at the cap must be accepted"), before);
            }
        }
    }
}

#[test]
fn immediate_action_rejects_header_mutation_over_operation_cap_after_suppression() {
    assert!(matches!(
        immediate_action(op_count_immediate(OP_CAP + 1, 0), true, &Default::default()),
        Ok(ImmediateAction::Suppress)
    ));
    for (set, remove) in [(OP_CAP + 1, 0), (OP_CAP + 1, LONG_REMOVE)] {
        assert!(matches!(
            immediate_action(op_count_immediate(set, remove), false, &Default::default()),
            Err(OP_LIMIT_DETAIL)
        ));
    }
    let Ok(ImmediateAction::Reply(valid)) =
        immediate_action(op_count_immediate(OP_CAP, LONG_REMOVE), false, &Default::default())
    else {
        panic!("a mutation at the set cap must be accepted, whatever its removal count");
    };
    let headers = valid.headers.expect("accepted headers are carried");
    assert_eq!(
        (headers.set_headers.len(), headers.remove_headers.len()),
        (OP_CAP, LONG_REMOVE)
    );
}

#[tokio::test]
async fn immediate_header_mutation_over_operation_cap_follows_bad_verdict_policy() {
    for (failure_mode_allow, expected_outcome) in [(true, "fail-open"), (false, "fail-close")] {
        let ext_proc = ExtProc::build(&test_config(failure_mode_allow)).expect("build must not dial");
        let mut session = MockPluginSession::new();
        expect_bad_verdict_outcome(&mut session, failure_mode_allow, 2);
        session.expect_queue_local_reply_header_op().never();
        session.expect_is_grpc_request().never();

        let request_owner = AttachedExtProc::test_lazy();
        let mut log = PluginLog::new("ExtProc");
        let result = ext_proc
            .handle_request_immediate(
                &request_owner,
                &mut session,
                &mut log,
                op_count_immediate(OP_CAP + 1, 0),
            )
            .await;
        assert_failure_policy(&result, failure_mode_allow);
        assert_eq!(request_owner.test_state(), (expected_outcome, "bad-verdict", true));
        assert!(log.contains(OP_LIMIT_DETAIL));

        let response_owner = AttachedExtProc::test_lazy();
        let mut log = PluginLog::new("ExtProc");
        let result = ext_proc
            .handle_response_header_immediate(
                &response_owner,
                &mut session,
                &mut log,
                op_count_immediate(OP_CAP + 1, LONG_REMOVE),
            )
            .await;
        assert_failure_policy(&result, failure_mode_allow);
        assert_eq!(
            response_owner.test_state(),
            (expected_outcome, "response-header-invalid-verdict", true)
        );
        assert!(log.contains(OP_LIMIT_DETAIL));
    }
}

#[tokio::test]
async fn immediate_header_mutation_at_operation_cap_is_queued_for_local_reply() {
    let ext_proc = ExtProc::build(&test_config(false)).expect("build must not dial");
    let mut session = MockPluginSession::new();
    session.expect_record_outcome().never();
    session.expect_is_grpc_request().return_const(false);
    session
        .expect_queue_local_reply_header_op()
        .times(OP_CAP + LONG_REMOVE)
        .returning(|_| Ok(()));
    let owner = AttachedExtProc::test_lazy();
    let result = ext_proc
        .handle_request_immediate(
            &owner,
            &mut session,
            &mut PluginLog::new("ExtProc"),
            op_count_immediate(OP_CAP, LONG_REMOVE),
        )
        .await;
    assert_eq!(
        result,
        PluginRunningResult::ErrResponse {
            status: 403,
            body: None
        }
    );
    assert_eq!(owner.test_state(), ("immediate-response", "request-immediate", true));
}

#[tokio::test]
async fn invalid_actions_and_denied_removals_reject_before_any_phase_side_effect() {
    for fail_open in [true, false] {
        for unknown in [true, false] {
            let mut config = test_config(fail_open);
            config.mutation_rules = serde_json::from_str(if unknown {
                r#"{"allow":[]}"#
            } else {
                r#"{"deny":["X-RM-*"],"onViolation":"Error"}"#
            })
            .unwrap();
            let plugin = ExtProc::build(&config).unwrap();
            let mut headers = op_count_mutation(2, 1);
            if unknown {
                headers.set_headers[1].append_action = 99;
            }
            let mut session = MockPluginSession::new();
            expect_bad_verdict_outcome(&mut session, fail_open, 2);
            let mut log = PluginLog::new("ExtProc");
            let mut common = CommonResponse {
                header_mutation: Some(headers.clone()),
                ..Default::default()
            };
            let result = plugin.apply_response_headers_response(&mut session, &mut log, common.clone());
            assert_failure_policy(&result, fail_open);
            common.body_mutation = Some(edgion_common::ext_proc::proto::BodyMutation {
                mutation: Some(body_mutation::Mutation::ClearBody(true)),
            });
            let failure = plugin
                .apply_request_common_response(&mut session, &mut log, None, common, true)
                .await
                .unwrap_err();
            assert_failure_policy(&failure, fail_open);
            let mut reply = op_count_immediate(0, 0);
            reply.headers = Some(headers);
            assert!(immediate_action(reply.clone(), false, &plugin.rules).is_err());
            assert!(matches!(
                immediate_action(reply, true, &plugin.rules),
                Ok(ImmediateAction::Suppress)
            ));
        }
    }
}
