//! GEP-2648 ancestor-status test suite for EdgionBackendTrafficPolicy.
//!
//! Fixture layout (edgion-tests/integration/conf/Status/EdgionBackendTrafficPolicy/):
//! - Gateway_edgion-test_ebtp-anc-gw-a.yaml / Gateway_edgion-test_ebtp-anc-gw-b.yaml
//! - HTTPRoute_edgion-test_ebtp-anc-route-a.yaml / HTTPRoute_edgion-test_ebtp-anc-route-b.yaml
//! - Service_edgion-test_ebtp-anc-svc-multi.yaml (reachable via both routes)
//! - Service_edgion-test_ebtp-anc-svc-a-only.yaml (reachable via route-a only)
//! - Service_edgion-test_ebtp-anc-svc-b-only.yaml (reachable via route-b only)
//! - EdgionBackendTrafficPolicy_edgion-test_ebtp-anc-a-win-multi.yaml (targets svc-multi)
//! - EdgionBackendTrafficPolicy_edgion-test_ebtp-anc-b-win-bonly.yaml (targets svc-b-only)
//! - EdgionBackendTrafficPolicy_edgion-test_ebtp-anc-z-loser.yaml (targets svc-a-only + svc-b-only)
//!
//! NOTE on conflict ordering: the FS conf center yields no creationTimestamp,
//! so oldest-wins falls back to the name tie-break — winners are named
//! `ebtp-anc-a-*`/`ebtp-anc-b-*` and the loser `ebtp-anc-z-*` (same trick as
//! the control-plane `Status/BackendTLSPolicy` conflict fixtures).

use super::helpers;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use async_trait::async_trait;
use serde_json::Value;
use std::time::{Duration, Instant};

pub struct EbtpAncestorStatusTestSuite;

const POLICY_NAMESPACE: &str = "edgion-test";

const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
const GW_A: &str = "ebtp-anc-gw-a";
const GW_B: &str = "ebtp-anc-gw-b";

fn ancestors(policy: &Value) -> &[Value] {
    policy["status"]["ancestors"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn condition<'a>(policy: &'a Value, gateway: &str, kind: &str) -> Option<&'a Value> {
    ancestors(policy).iter().find_map(|ancestor| {
        if ancestor["ancestorRef"]["name"] != gateway {
            return None;
        }
        ancestor["conditions"].as_array()?.iter().find(|c| c["type"] == kind)
    })
}

fn accepted(policy: &Value, gateway: &str, status: &str, reason: &str) -> bool {
    condition(policy, gateway, "Accepted").is_some_and(|c| c["status"] == status && c["reason"] == reason)
}

fn both_gateways_ready(policy: &Value) -> bool {
    ancestors(policy).len() == 2
        && [GW_A, GW_B].iter().all(|gateway| {
            accepted(policy, gateway, "True", "Accepted")
                && condition(policy, gateway, "ResolvedRefs").is_some_and(|c| c["status"] == "True")
        })
}

fn all_ancestors_stamped(policy: &Value) -> bool {
    let entries = ancestors(policy);
    !entries.is_empty()
        && entries.iter().all(|entry| {
            entry["controllerName"].as_str().is_some_and(|name| !name.is_empty())
                && entry["ancestorRef"]["kind"] == "Gateway"
        })
}

fn only_b_conflicted(policy: &Value) -> bool {
    accepted(policy, GW_A, "True", "Accepted") && accepted(policy, GW_B, "False", "Conflicted")
}

fn only_b_accepted(policy: &Value) -> bool {
    ancestors(policy).len() == 1 && accepted(policy, GW_B, "True", "Accepted")
}

// The Controller may publish partial ancestry while Route and Service dependencies settle.
// Check the entire case against one response on every attempt.
fn policy_case(
    name: &'static str,
    policy: &'static str,
    expected: &'static str,
    accept: fn(&Value) -> bool,
) -> TestCase {
    TestCase::new(
        name,
        format!("{policy} should report {expected}"),
        move |ctx: TestContext| {
            Box::pin(async move {
                let start = Instant::now();
                match helpers::wait_resource_status(
                    &ctx,
                    "EdgionBackendTrafficPolicy",
                    POLICY_NAMESPACE,
                    policy,
                    STATUS_TIMEOUT,
                    accept,
                )
                .await
                {
                    Ok(_) => TestResult::passed_with_message(start.elapsed(), format!("{policy}: {expected}")),
                    Err(last) => TestResult::failed(
                        start.elapsed(),
                        format!("{policy}: expected {expected} within {STATUS_TIMEOUT:?}, last observation: {last}"),
                    ),
                }
            })
        },
    )
}

#[async_trait]
impl TestSuite for EbtpAncestorStatusTestSuite {
    fn name(&self) -> &str {
        "EdgionBackendTrafficPolicy Status"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![
            policy_case(
                "winner_reports_two_ancestors",
                "ebtp-anc-a-win-multi",
                "exactly ebtp-anc-gw-a and ebtp-anc-gw-b, each Accepted=True/Accepted and ResolvedRefs=True",
                both_gateways_ready,
            ),
            policy_case(
                "every_ancestor_stamped_with_controller_name",
                "ebtp-anc-a-win-multi",
                "nonempty ancestors, each with a nonempty controllerName and ancestorRef.kind=Gateway",
                all_ancestors_stamped,
            ),
            policy_case(
                "loser_conflicted_on_affected_ancestor_only",
                "ebtp-anc-z-loser",
                "Accepted=True/Accepted on ebtp-anc-gw-a and Accepted=False/Conflicted on ebtp-anc-gw-b",
                only_b_conflicted,
            ),
            policy_case(
                "single_gateway_winner_has_one_ancestor",
                "ebtp-anc-b-win-bonly",
                "only ebtp-anc-gw-b with Accepted=True/Accepted",
                only_b_accepted,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn winner(gateway: &str) -> Value {
        json!({
            "ancestorRef": {"name": gateway, "kind": "Gateway"},
            "controllerName": "edgion.io/gateway-controller",
            "conditions": [
                {"type": "Accepted", "status": "True", "reason": "Accepted"},
                {"type": "ResolvedRefs", "status": "True"}
            ]
        })
    }

    #[test]
    fn winner_needs_both_exact_gateways_and_all_conditions_in_one_response() {
        let ready = json!({"status": {"ancestors": [winner(GW_B), winner(GW_A)]}});
        assert!(both_gateways_ready(&ready));
        for index in 0..2 {
            for field in ["status", "reason"] {
                let mut wrong = ready.clone();
                wrong["status"]["ancestors"][index]["conditions"][0][field] = json!("Unknown");
                assert!(!both_gateways_ready(&wrong));
            }
            let mut partial = ready.clone();
            partial["status"]["ancestors"][index]["conditions"][1]["status"] = json!("False");
            assert!(!both_gateways_ready(&partial));
        }
        for entries in [
            vec![winner(GW_A)],
            vec![winner(GW_A), winner(GW_A)],
            vec![winner(GW_B), winner("other")],
            vec![winner(GW_B), winner(GW_A), winner("other")],
        ] {
            assert!(!both_gateways_ready(&json!({"status": {"ancestors": entries}})));
        }
    }

    #[test]
    fn absent_status_or_empty_ancestors_never_pass() {
        for policy in [json!({}), json!({"status": {"ancestors": []}})] {
            assert!(!both_gateways_ready(&policy));
            assert!(!all_ancestors_stamped(&policy));
            assert!(!only_b_conflicted(&policy));
            assert!(!only_b_accepted(&policy));
        }
    }

    #[test]
    fn every_entry_needs_a_controller_and_gateway_kind() {
        let mut policy = json!({"status": {"ancestors": [winner(GW_A), winner(GW_B)]}});
        assert!(all_ancestors_stamped(&policy));
        policy["status"]["ancestors"][1]["controllerName"] = json!("");
        assert!(!all_ancestors_stamped(&policy));
        policy["status"]["ancestors"][1] = winner(GW_B);
        policy["status"]["ancestors"][0]["ancestorRef"]["kind"] = json!("Service");
        assert!(!all_ancestors_stamped(&policy));
    }

    #[test]
    fn conflict_is_specific_to_b_and_the_single_winner_is_exact() {
        let mut policy = json!({"status": {"ancestors": [winner(GW_A), winner(GW_B)]}});
        assert!(!only_b_accepted(&policy));
        assert!(!only_b_conflicted(&policy));
        policy["status"]["ancestors"][1]["conditions"][0]["status"] = json!("False");
        assert!(!only_b_conflicted(&policy));
        policy["status"]["ancestors"][1]["conditions"][0]["reason"] = json!("Conflicted");
        assert!(only_b_conflicted(&policy));
        policy["status"]["ancestors"][0]["conditions"] = json!([]);
        assert!(!only_b_conflicted(&policy));
        assert!(!only_b_accepted(&json!({"status": {"ancestors": [winner(GW_A)]}})));
        assert!(only_b_accepted(&json!({"status": {"ancestors": [winner(GW_B)]}})));
    }
}
