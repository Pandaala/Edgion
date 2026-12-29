use super::ScenarioCtx;
use crate::dynamic::scenario::Scenario;
use crate::dynamic::scenarios::{
    basic_auth_dynamic, body_dynamic, btlsp_ref_flap, canary_hot_swap, condition_refs_dynamic,
};
use crate::framework::TestContext;
use anyhow::Result;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) struct Recorder(Arc<Mutex<Script>>);
#[derive(Default)]
struct Script {
    calls: Vec<String>,
    failures: Vec<usize>,
    first_delete_status: Option<reqwest::StatusCode>,
}
impl Recorder {
    pub(crate) fn with_failures(failures: &[usize]) -> Self {
        let recorder = Self::default();
        recorder.0.lock().failures = failures.to_vec();
        recorder
    }

    pub(crate) fn record(&self, operation: String) -> Result<()> {
        let mut script = self.0.lock();
        let index = script.calls.len();
        script.calls.push(operation);
        if script.failures.contains(&index) {
            anyhow::bail!("injected operation {index}");
        }
        Ok(())
    }
    pub(crate) fn calls(&self) -> Vec<String> {
        self.0.lock().calls.clone()
    }

    pub(crate) fn delete(
        &self,
        controller: &str,
        (kind, namespace, name): (&str, &str, &str),
    ) -> std::result::Result<reqwest::StatusCode, &'static str> {
        self.record(format!("cleanup:{controller}/{kind}/{namespace}/{name}"))
            .map_err(|_| "injected delete error")?;
        Ok(self
            .0
            .lock()
            .first_delete_status
            .take()
            .unwrap_or(reqwest::StatusCode::NO_CONTENT))
    }
}

fn scenarios() -> [&'static Scenario; 7] {
    [
        basic_auth_dynamic::SCENARIO,
        basic_auth_dynamic::GROUPED_SCENARIO,
        body_dynamic::SCENARIO,
        btlsp_ref_flap::SCENARIO,
        canary_hot_swap::SCENARIO,
        crate::dynamic::scenarios::rate_limit_local_dynamic::SCENARIO,
        condition_refs_dynamic::SCENARIO,
    ]
}
pub(crate) fn context(root: &Path, scenario: &Scenario, recorder: Recorder) -> ScenarioCtx {
    ScenarioCtx {
        operations: Some(recorder),
        test_ctx: TestContext::new(
            "127.0.0.1".into(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            None,
            None,
            false,
            false,
            root.join("access.log"),
        ),
        conf_root: root.into(),
        conf_path: scenario.conf_path.into(),
        controller_url: "invalid-controller-url".into(),
        gateway_url: String::new(),
        project_root: root.into(),
    }
}
fn fixture_root(kubernetes: bool) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(if kubernetes { "k8s/conf" } else { "integration/conf" })
}

#[tokio::test]
async fn edgion_tls_last_known_good_restores_every_fixture_after_initial_barrier_failure() {
    crate::install_test_crypto_provider();
    let scenario = crate::dynamic::scenarios::edgion_tls_last_known_good::SCENARIO;
    let fixtures = [
        "apply:initial/Secret_lkg-secret.yaml",
        "apply:initial/Gateway.yaml",
        "apply:initial/Gateway_owner.yaml",
        "apply:initial/EdgionTls.yaml",
    ];
    for root in [fixture_root(false), fixture_root(true)] {
        let temp = tempfile::tempdir().unwrap();
        let recorder = Recorder::default();
        recorder.0.lock().failures = vec![4, 5, 7];
        let mut ctx = context(temp.path(), scenario, recorder.clone());
        ctx.conf_root = root;
        for apply in fixtures {
            assert!(ctx.resolve(apply.trim_start_matches("apply:")).is_file());
        }
        let error = (scenario.run)(ctx).await.unwrap_err();
        let calls = recorder.calls();
        assert_eq!(calls[..4], fixtures);
        assert_eq!(calls[4], "phase:initial");
        assert_eq!(calls[5..], fixtures);
        for index in [4, 5, 7] {
            assert!(format!("{error:#}").contains(&format!("injected operation {index}")));
        }
    }
}

#[tokio::test]
async fn retained_listener_cleanup_retries_the_alias_and_attempts_every_owned_resource() {
    crate::install_test_crypto_provider();
    let scenario = crate::dynamic::scenarios::retained_listener_handles::SCENARIO;
    let keys = [
        "Gateway/edgion-test/retained-handles-alias",
        "Gateway/edgion-test/retained-handles-gateway",
        "HTTPRoute/edgion-test/retained-handles-http",
        "GRPCRoute/edgion-test/retained-handles-grpc",
        "TCPRoute/edgion-test/retained-handles-tcp",
    ];
    for (index, operation, alias_status) in [
        (2, "apply:updates/alias.yaml", 404),
        (3, "wait:Aliased", 403),
        (4, "delete:delete/alias.txt", 204),
    ] {
        let recorder = Recorder::with_failures(&[index]);
        recorder.0.lock().first_delete_status = Some(reqwest::StatusCode::from_u16(alias_status).unwrap());
        let ctx = context(&fixture_root(false), scenario, recorder.clone());
        let cleanup = keys.map(|key| format!("cleanup:{}/{key}", ctx.controller_url));
        let error = (scenario.run)(ctx).await.unwrap_err().to_string();
        assert_eq!(recorder.calls()[index], operation);
        assert!(error.contains(&format!("injected operation {index}")), "{error}");
        assert_eq!(
            error.contains("retained listener cleanup"),
            alias_status == 403,
            "{error}"
        );
        if alias_status == 403 {
            assert!(error.contains("retained-handles-alias: HTTP 403"), "{error}");
        }
        assert_eq!(recorder.calls()[index + 1..], cleanup);
    }
}

async fn execute(scenario: &'static Scenario, root: &Path, failures: &[usize]) -> (Result<()>, Vec<String>) {
    let recorder = Recorder::with_failures(failures);
    let result = (scenario.run)(context(root, scenario, recorder.clone())).await;
    (result, recorder.calls())
}

#[tokio::test]
async fn connection_limit_attempts_initial_reset_even_if_the_recovery_barrier_fails() {
    let scenario = crate::dynamic::scenarios::gateway_connection_limit_reload::SCENARIO;
    // Fail each apply before it opens sockets. Setup, recovery and reset
    // must all run and retain their individual errors.
    let (result, calls) = execute(scenario, &fixture_root(false), &[0, 1, 2]).await;
    assert_eq!(
        calls,
        ["apply:updates/off.yaml", "apply:updates/off.yaml", "apply:initial"]
    );
    let error = format!("{:#}", result.unwrap_err());
    for index in 0..3 {
        assert!(error.contains(&format!("injected operation {index}")), "{error}");
    }
}

fn reset_count(scenario: &Scenario) -> usize {
    match scenario.id {
        "BodyDynamic" | "CanaryHotSwap" => 2,
        "ConditionRefsDynamic" => 5,
        _ => 1,
    }
}
fn cleanup_start(scenario: &Scenario, calls: &[String]) -> usize {
    calls.len() - reset_count(scenario) - if scenario.id == "ConditionRefsDynamic" { 4 } else { 1 }
}

#[tokio::test]
async fn real_scenario_futures_restore_after_every_setup_transition_and_barrier_error() {
    for root in [fixture_root(false), fixture_root(true)] {
        for scenario in scenarios() {
            let (result, baseline) = execute(scenario, &root, &[]).await;
            result.unwrap();
            let start = cleanup_start(scenario, &baseline);
            let resets = &baseline[start..start + reset_count(scenario)];
            assert!(resets.iter().all(|call| call.starts_with("apply:")));
            for failed in 0..start {
                let (result, calls) = execute(scenario, &root, &[failed]).await;
                assert!(format!("{:#}", result.unwrap_err()).contains(&format!("injected operation {failed}")));
                // A setup-directory failure may already have applied earlier documents.
                // Cleanup must not depend on whether the setup operation returned success.
                assert_eq!(
                    &calls[failed + 1..failed + 1 + resets.len()],
                    resets,
                    "{} at {failed}",
                    scenario.id
                );
                assert_eq!(&calls[..=failed], &baseline[..=failed]);
                assert_eq!(&calls[failed + 1..], &baseline[start..]);
            }
        }
    }
}

#[tokio::test]
async fn every_reset_is_attempted_and_recovery_errors_do_not_hide_other_groups() {
    for scenario in scenarios() {
        let root = fixture_root(false);
        let (_, baseline) = execute(scenario, &root, &[]).await;
        let start = cleanup_start(scenario, &baseline);
        let count = reset_count(scenario);
        for failed in start..baseline.len() {
            let (result, calls) = execute(scenario, &root, &[failed]).await;
            assert!(format!("{:#}", result.unwrap_err()).contains(&format!("injected operation {failed}")));
            assert_eq!(&calls[start..start + count], &baseline[start..start + count]);
            if failed >= start + count {
                assert_eq!(calls, baseline);
            } else if scenario.id == "ConditionRefsDynamic" {
                let failed_reset = failed - start;
                let expected: Vec<_> = [
                    (failed_reset != 4, "phase:initial"),
                    (failed_reset != 3, "phase:ip-initial"),
                    (failed_reset >= 3, "phase:realip-trusted"),
                    (failed_reset != 2, "phase:secondary-restored"),
                ]
                .into_iter()
                .filter_map(|(ready, phase)| ready.then_some(phase))
                .collect();
                assert_eq!(&calls[start + count..], expected.as_slice());
            } else {
                assert_eq!(calls.len(), start + count);
            }
        }
        let (result, calls) = execute(scenario, &root, &[0, 1]).await;
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("injected operation 0") && error.contains("injected operation 1"));
        assert!(error.contains("fixture restoration failed"));
        assert_eq!(&calls[1..1 + count], &baseline[start..start + count]);
    }
}

#[tokio::test]
async fn owned_reset_paths_exist_in_both_tracked_topologies_and_preserve_phase_order() {
    let phase_sequences = [
        vec!["initial", "update", "initial"],
        vec!["initial", "update", "initial"],
        vec!["initial", "capped", "restored", "rejected", "initial"],
        vec!["initial", "invalid", "valid", "initial"],
        vec!["initial", "final", "initial"],
        vec!["initial", "invalid", "update", "initial"],
        vec![
            "initial",
            "ip-initial",
            "ip-updated",
            "ip-unavailable",
            "ip-initial",
            "ip-unavailable",
            "ip-initial",
            "ip-unavailable",
            "ip-initial",
            "realip-trusted",
            "realip-plugin-fallback",
            "realip-trusted",
            "realip-plugin-fallback",
            "realip-trusted",
            "realip-global-fallback",
            "realip-trusted",
            "realip-global-fallback",
            "realip-trusted",
            "realip-global-fallback",
            "realip-trusted",
            "updated",
            "deleted",
            "initial",
            "initial",
            "ip-initial",
            "realip-trusted",
            "secondary-restored",
        ],
    ];
    for root in [fixture_root(false), fixture_root(true)] {
        for (scenario, expected) in scenarios().into_iter().zip(&phase_sequences) {
            let (result, calls) = execute(scenario, &root, &[]).await;
            result.unwrap();
            let actual: Vec<_> = calls.iter().filter_map(|call| call.strip_prefix("phase:")).collect();
            assert_eq!(&actual, expected, "{}", scenario.id);
            for call in &calls {
                if let Some(path) = call.strip_prefix("apply:") {
                    assert!(root.join(scenario.conf_path).join(path).exists(), "{path}");
                }
            }
            let inventory = root.join(scenario.conf_path).join("endpoint-inventory.tsv");
            if inventory.exists() {
                let inventory = std::fs::read_to_string(inventory).unwrap();
                for phase in actual {
                    assert!(inventory.lines().any(|line| line.split('\t').next() == Some(phase)));
                }
            }
        }
    }
    let relative = "EdgionPlugins/ConditionRefsDynamic/DynamicTest/initial/00_EdgionConfigData_realip-secondary.yaml";
    let local: serde_json::Value =
        edgion_resources::yaml::from_str(&std::fs::read_to_string(fixture_root(false).join(relative)).unwrap())
            .unwrap();
    let k8s: serde_json::Value =
        edgion_resources::yaml::from_str(&std::fs::read_to_string(fixture_root(true).join(relative)).unwrap()).unwrap();
    assert_eq!(local, k8s);
    for fixture in [
        include_str!(
            "../../../../integration/conf/EdgionPlugins/BasicAuth/DynamicTest/initial_grouped/01_Secret_partner_a.yaml"
        ),
        include_str!(
            "../../../../integration/conf/EdgionPlugins/BasicAuth/DynamicTest/initial_grouped/02_Secret_partner_b.yaml"
        ),
    ] {
        let value: serde_json::Value = edgion_resources::yaml::from_str(fixture).unwrap();
        assert_eq!(value["kind"].as_str(), Some("Secret"));
        assert!(matches!(
            value["stringData"]["username"].as_str(),
            Some("alice" | "bob")
        ));
        assert!(!value["stringData"]["password"].as_str().unwrap().is_empty());
    }
}

#[tokio::test]
async fn shared_defaults_restore_uses_the_same_owner_in_both_topologies() {
    let config_map: serde_json::Value =
        edgion_resources::yaml::from_str(include_str!("../../../../k8s/kubernetes/gateway/configmap.yaml")).unwrap();
    let gateway: serde_json::Value =
        edgion_resources::yaml::from_str(config_map["data"]["edgion-gateway.yaml"].as_str().unwrap()).unwrap();
    for root in [fixture_root(false), fixture_root(true)] {
        let recorder = Recorder::default();
        let ctx = context(
            &root,
            crate::dynamic::scenarios::ext_proc_tls_policy_recovery::SCENARIO,
            recorder.clone(),
        );
        ctx.restore_shared_defaults_egc().await.unwrap();
        let calls = recorder.calls();
        let path = root.join(calls[0].strip_prefix("restore:").unwrap());
        let owner: serde_json::Value =
            edgion_resources::yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(owner["kind"], "EdgionGatewayConfig");
        assert_eq!(owner["metadata"]["name"], "integration-shared-defaults");
        assert_eq!(owner["metadata"]["name"], gateway["gateway"]["shared_defaults_egc"]);
        assert_eq!(owner["spec"], serde_json::json!({}));
    }
}

#[tokio::test]
async fn dns_family_scenario_restores_all_owners_after_any_transition_or_reset_failure() {
    let scenario = crate::dynamic::scenarios::dns_resolution_flap::SCENARIO;
    let root = fixture_root(false);
    let (result, baseline) = execute(scenario, &root, &[]).await;
    result.unwrap();
    let mut resets = vec![
        "apply:initial/00_EdgionGatewayConfig_dns-flap-egc.yaml",
        "apply:initial/02_Gateway_edgion-test_dns-flap-gateway.yaml",
        "apply:initial/01_Service_edgion-default_dns-flap.yaml",
        "apply:initial/00_LinkSys_edgion-default_dns-flap-local.yaml",
    ];
    if std::env::var("EDGION_TEST_K8S_MODE").as_deref() != Ok("true") {
        assert!(baseline.iter().any(|op| op == "gateway-family:ipv6Only"));
        resets.insert(0, "restore:base/EdgionGatewayConfig_integration-shared-defaults.yaml");
    }
    let start = baseline.len() - resets.len() - 1;
    assert_eq!(&baseline[start..start + resets.len()], resets.as_slice());
    assert_eq!(baseline.last().unwrap(), "phase:failing");
    for failure in 0..baseline.len() {
        let (result, calls) = execute(scenario, &root, &[failure]).await;
        assert!(result.is_err());
        let cleanup = if failure < start { failure + 1 } else { start };
        assert_eq!(
            &calls[cleanup..cleanup + resets.len()],
            resets.as_slice(),
            "failure at {failure}"
        );
    }
    let (result, calls) = execute(scenario, &root, &[0, 1]).await;
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("injected operation 0") && error.contains("injected operation 1"));
    assert_eq!(&calls[1..1 + resets.len()], resets.as_slice());
}
