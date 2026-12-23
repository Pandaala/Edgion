use super::*;
use crate::plugins::runtime::traits::session::MockPluginSession;
use base64::{engine::general_purpose::STANDARD, Engine};
use parking_lot::Mutex;

#[tokio::test]
async fn open_streams_do_not_exhaust_a_plugin_pool_but_storage_can_refuse_publication() {
    let descriptor = include_bytes!("../../../../../../edgion-tests/proto/grpc_json_transcoding/test.pb");
    let config = serde_json::from_value(serde_json::json!({
        "descriptor": {"type":"inline", "base64":STANDARD.encode(descriptor)},
        "services":["test.TestService"]
    }))
    .unwrap();
    let plugin = GrpcJsonTranscoder::create_inline(&config, BodyRequirement::fail_close()).unwrap();
    let plans = Arc::new(Mutex::new(Vec::new()));
    let mut session = MockPluginSession::new();
    session.expect_grpc_transcoding_allowed().return_const(true);
    session.expect_get_method().return_const("GET".to_string());
    session.expect_get_wire_path().return_const("/v1/numbers".to_string());
    session.expect_get_path().return_const("/v1/numbers".to_string());
    session.expect_request_query().return_const(None);
    session.expect_ctx().return_const(crate::EdgionHttpContext::default());
    session.expect_ensure_request_body().returning(|_| Ok(0));
    session.expect_set_response_header().times(1).returning(|_, _| Ok(()));
    session.expect_record_error().times(1).return_const(());
    session.expect_overwrite_request_body().times(80).returning(|_| Ok(()));
    session
        .expect_overwrite_request_body()
        .times(1)
        .return_once(|_| Err(BodyReadError::CapacityExceeded));
    session.expect_set_upstream_method().returning(|_| Ok(()));
    session.expect_set_upstream_uri().returning(|_| Ok(()));
    session.expect_remove_request_header().returning(|_| Ok(()));
    session.expect_set_request_header().returning(|_, _| Ok(()));
    let installed = plans.clone();
    session
        .expect_install_grpc_transcoding()
        .times(80)
        .returning(move |plan| {
            assert!(plan.streaming());
            installed.lock().push(plan);
            true
        });
    let mut log = PluginLog::new("GrpcJsonTranscoder");
    for _ in 0..80 {
        assert_eq!(
            plugin.run_request(&mut session, &mut log).await,
            PluginRunningResult::Nothing
        );
    }
    assert_eq!(plans.lock().len(), 80);
    assert!(matches!(
        plugin.run_request(&mut session, &mut log).await,
        PluginRunningResult::ErrResponse { status: 503, .. }
    ));
    assert_eq!(plans.lock().len(), 80);
}
