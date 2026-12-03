//! IP slots publish read authority independently of target availability. Other
//! ConfigData consumers retain their Controller reference diagnostics.

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::suites::status::helpers::{controller_local_conditions, wait_resource_status};
use async_trait::async_trait;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Namespace that owns the `EdgionPlugins` resources (the referrer).
const PLUGIN_NS: &str = "edgion-test";
/// Namespace that owns the `EdgionConfigData` resources (the target).
const DATA_NS: &str = "edgion-default";

/// `ReferenceGrant` in `DATA_NS` permitting `EdgionPlugins` from `PLUGIN_NS` to
/// reference any `EdgionConfigData`.  Applied / deleted during dynamic scenarios.
const REFERENCE_GRANT_YAML: &str = r#"apiVersion: gateway.networking.k8s.io/v1beta1
kind: ReferenceGrant
metadata:
  name: allow-edgion-test-ecd
  namespace: edgion-default
spec:
  from:
    - group: edgion.io
      kind: EdgionPlugins
      namespace: edgion-test
  to:
    - group: edgion.io
      kind: EdgionConfigData
"#;

pub struct EdgionConfigDataRefGrantTestSuite;

fn resolved(resource: &Value, status: &str, reason: &str) -> bool {
    controller_local_conditions(&resource["status"]).is_some_and(|conditions| {
        conditions
            .iter()
            .any(|c| c["type"] == "ResolvedRefs" && c["status"] == status && c["reason"] == reason)
    })
}

async fn wait_ip_scope(ctx: &TestContext, name: &str, proof: &str, scope: &str) -> Result<(), String> {
    wait_resource_status(
        ctx,
        "EdgionPlugins",
        PLUGIN_NS,
        name,
        Duration::from_secs(10),
        |resource| {
            resolved(resource, "True", "ResolvedRefs")
                && resource["spec"]["requestPlugins"][0]["config"][proof]["slots"][0]["scope"] == scope
        },
    )
    .await
    .map(|_| ())
    .map_err(|error| format!("{name}: expected {proof} scope {scope} and ResolvedRefs=True: {error}"))
}

fn ip_scope_case(name: &'static str, proof: &'static str, scope: &'static str) -> TestCase {
    TestCase::new(
        name,
        format!("Published {proof} has scope {scope} with intrinsic ResolvedRefs=True"),
        move |ctx| {
            Box::pin(async move {
                let start = Instant::now();
                match wait_ip_scope(&ctx, name, proof, scope).await {
                    Ok(()) => TestResult::passed(start.elapsed()),
                    Err(error) => TestResult::failed(start.elapsed(), error),
                }
            })
        },
    )
}

fn non_ip_denial(name: &'static str) -> TestCase {
    TestCase::new(
        name,
        "Cross-namespace ConfigData dependency reports RefNotPermitted",
        move |ctx| {
            Box::pin(async move {
                let start = Instant::now();
                match wait_resource_status(
                    &ctx,
                    "EdgionPlugins",
                    PLUGIN_NS,
                    name,
                    Duration::from_secs(10),
                    |resource| resolved(resource, "False", "RefNotPermitted"),
                )
                .await
                {
                    Ok(_) => TestResult::passed(start.elapsed()),
                    Err(error) => TestResult::failed(start.elapsed(), error),
                }
            })
        },
    )
}

async fn grant_cycle(ctx: &TestContext) -> Result<(), String> {
    let name = "ecd-deny-refs-cross-ns";
    let proof = "resolvedDenyRefs";
    wait_ip_scope(ctx, name, proof, "clusterOnly").await?;
    ctx.apply_yaml(REFERENCE_GRANT_YAML).await?;
    let granted = wait_ip_scope(ctx, name, proof, "grantAuthorized").await;
    ctx.delete_resource("ReferenceGrant", DATA_NS, "allow-edgion-test-ecd")
        .await?;
    let revoked = wait_ip_scope(ctx, name, proof, "clusterOnly").await;
    granted.and(revoked)
}

#[async_trait]
impl TestSuite for EdgionConfigDataRefGrantTestSuite {
    fn name(&self) -> &str {
        "Status/RefGrant/EdgionConfigData"
    }

    fn port_key(&self) -> Option<&str> {
        None
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![
            ip_scope_case("ecd-deny-refs-cross-ns", "resolvedDenyRefs", "clusterOnly"),
            ip_scope_case("ecd-allow-refs-cross-ns", "resolvedAllowRefs", "clusterOnly"),
            ip_scope_case("ecd-cluster-ref-cross-ns", "resolvedDenyRefs", "clusterOnly"),
            ip_scope_case("ecd-same-ns-ref", "resolvedDenyRefs", "sameNamespace"),
            ip_scope_case("ecd-missing-ref", "resolvedAllowRefs", "sameNamespace"),
            non_ip_denial("ecd-override-ref-cross-ns"),
            non_ip_denial("ecd-active-profile-ref-cross-ns"),
            TestCase::new(
                "grant_cycle",
                "Adding and revoking a Grant changes the published IP scope",
                |ctx| {
                    Box::pin(async move {
                        let start = Instant::now();
                        match grant_cycle(&ctx).await {
                            Ok(()) => TestResult::passed(start.elapsed()),
                            Err(error) => TestResult::failed(start.elapsed(), error),
                        }
                    })
                },
            ),
        ]
    }
}
