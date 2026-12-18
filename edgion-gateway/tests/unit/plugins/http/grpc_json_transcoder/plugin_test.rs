use super::*;
use crate::plugins::resource_budget::{PluginBudget, ResourceBudgetConfig, GRPC_RETAINED, TEST_BUDGET};
use crate::plugins::runtime::traits::session::MockPluginSession;
use base64::{engine::general_purpose::STANDARD, Engine};
use parking_lot::Mutex;
use std::sync::LazyLock;

#[tokio::test]
async fn two_open_streams_admit_a_third_request_and_reject_only_at_the_byte_limit() {
    static BUDGET: LazyLock<PluginBudget> = LazyLock::new(|| {
        // Room for one peak and two retained exchanges in addition to response scratch.
        let mut config = ResourceBudgetConfig::default();
        config.limits.grpc_json_transcoder = Some("70MiB".into());
        config.resolve().unwrap()
    });
    TEST_BUDGET
        .scope(&BUDGET, async {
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
            session.expect_get_path().return_const("/v1/numbers".to_string());
            session.expect_request_query().return_const(None);
            session.expect_ctx().return_const(crate::EdgionHttpContext::default());
            session.expect_ensure_request_body().returning(|_| Ok(0));
            session.expect_set_response_header().times(1).returning(|_, _| Ok(()));
            session.expect_overwrite_request_body().times(4).returning(|_| Ok(()));
            session.expect_set_upstream_method().returning(|_| Ok(()));
            session.expect_set_upstream_uri().returning(|_| Ok(()));
            session.expect_remove_request_header().returning(|_| Ok(()));
            session.expect_set_request_header().returning(|_, _| Ok(()));
            let installed = plans.clone();
            session
                .expect_install_grpc_transcoding()
                .times(4)
                .returning(move |plan| {
                    assert!(plan.streaming());
                    installed.lock().push(plan);
                    true
                });
            let mut log = PluginLog::new("GrpcJsonTranscoder");
            for active in 1..=3 {
                assert_eq!(
                    plugin.run_request(&mut session, &mut log).await,
                    PluginRunningResult::Nothing
                );
                assert_eq!(BUDGET.used(Kind::Grpc), active * GRPC_RETAINED);
            }
            assert!(matches!(
                plugin.run_request(&mut session, &mut log).await,
                PluginRunningResult::ErrResponse { status: 503, .. }
            ));
            assert_eq!(BUDGET.used(Kind::Grpc), 3 * GRPC_RETAINED);
            assert!(plans.lock().pop().is_some());
            assert_eq!(
                plugin.run_request(&mut session, &mut log).await,
                PluginRunningResult::Nothing
            );
            plans.lock().clear();
            assert_eq!(BUDGET.used(Kind::Grpc), 0);
        })
        .await;
}
