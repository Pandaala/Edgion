use super::*;
use crate::dynamic::ctx::restoration_tests::{context, Recorder};
use std::path::Path;

#[tokio::test]
async fn temporary_gateways_are_deleted_from_the_apply_controller() {
    crate::install_test_crypto_provider();
    let recorder = Recorder::default();
    let mut ctx = context(Path::new("."), SCENARIO, recorder.clone());
    ctx.controller_url = "http://controller.invalid".into();
    ctx.test_ctx.target_host = "traffic.invalid".into();
    reset_shared(&ctx).await.unwrap();
    reset_tcp_recovery(&ctx).await.unwrap();
    let calls = recorder.calls();
    let deletes: Vec<_> = calls.iter().filter_map(|call| call.strip_prefix("cleanup:")).collect();
    assert_eq!(
        deletes,
        [
            "http://controller.invalid/Gateway/edgion-test/shared-policy-duplicate",
            "http://controller.invalid/Gateway/edgion-test/shared-policy-tcp-pending",
            "http://controller.invalid/TCPRoute/edgion-test/shared-policy-tcp-recovery",
        ]
    );
}

#[tokio::test]
async fn restore_attempts_each_shared_owner_and_route_after_failure() {
    crate::install_test_crypto_provider();
    let fixtures = [
        "bootstrap/gateway-a.yaml",
        "bootstrap/gateway-b.yaml",
        "bootstrap/z-shared-tcp.yaml",
    ];
    for tree in ["integration/conf", "k8s/conf"] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(tree);
        for failures in [&[0][..], &[1], &[0, 1, 2]] {
            let recorder = Recorder::with_failures(failures);
            let ctx = context(&root, SCENARIO, recorder.clone());
            let error = restore(&ctx).await.unwrap_err().to_string();
            assert_eq!(recorder.calls(), fixtures.map(|path| format!("apply:{path}")));
            for path in fixtures {
                assert!(ctx.resolve(path).is_file(), "{tree}/{path}");
            }
            for index in failures {
                assert!(error.contains(&format!("injected operation {index}")), "{error}");
            }
        }
    }
}
