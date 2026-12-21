//! Verify both supported-but-missing and unsupported rule-level plugin references.

use crate::dynamic::status::attachment_conditions;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::suites::status::helpers::wait_resource_status;
use std::time::{Duration, Instant};

pub struct DanglingExtensionRefTestSuite;

fn expect_plugin_error(name: &'static str, host: &'static str, path: &'static str) -> TestCase {
    TestCase::new(
        name,
        "The runtime returns a generic gateway error for the matched filter",
        move |ctx: TestContext| {
            Box::pin(async move {
                let start = Instant::now();
                let result = async {
                    let response = ctx
                        .http_client
                        .get(format!("{}{path}", ctx.http_url()))
                        .header("host", host)
                        .send()
                        .await?;
                    let status = response.status();
                    let body = response.text().await?;
                    anyhow::ensure!(
                        status == 500 && body == r#"{"message":"Internal gateway error"}"#,
                        "expected generic gateway error, got HTTP {status}"
                    );
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                match result {
                    Ok(()) => TestResult::passed(start.elapsed()),
                    Err(error) => TestResult::failed(start.elapsed(), error.to_string()),
                }
            })
        },
    )
}

fn unsupported_status() -> TestCase {
    TestCase::new(
        "unsupported_extension_ref_kind_status",
        "The attached rule reports its unresolved target",
        |ctx: TestContext| {
            Box::pin(async move {
                let start = Instant::now();
                let parent = serde_json::from_value(serde_json::json!({
                    "name": "edgion-plugins-gateway", "namespace": "edgion-test"
                }))
                .expect("valid fixture Gateway reference");
                let result = wait_resource_status(
                    &ctx,
                    "HTTPRoute",
                    "edgion-default",
                    "unsupported-extension-ref-kind-route",
                    Duration::from_secs(10),
                    |route| {
                        let Ok(conditions) = attachment_conditions(route, "parents", "parentRef", &parent) else {
                            return false;
                        };
                        conditions.iter().any(|c| {
                            c["type"] == "ResolvedRefs" && c["status"] == "False" && c["reason"] == "InvalidKind"
                        }) && conditions
                            .iter()
                            .any(|c| c["type"] == "Accepted" && c["status"] == "True")
                            && conditions.iter().all(|c| c["type"] != "PartiallyInvalid")
                    },
                )
                .await;
                match result {
                    Ok(_) => TestResult::passed(start.elapsed()),
                    Err(error) => TestResult::failed(start.elapsed(), error),
                }
            })
        },
    )
}

impl TestSuite for DanglingExtensionRefTestSuite {
    fn name(&self) -> &str {
        "HTTPRoute Dangling ExtensionRef Tests"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![
            expect_plugin_error(
                "dangling_extension_ref_returns_500",
                "dangling-extension-ref.example.com",
                "/dangling",
            ),
            expect_plugin_error(
                "unsupported_extension_ref_remains_matched",
                "unsupported-extension-ref-kind.example.com",
                "/unsupported-kind",
            ),
            unsupported_status(),
        ]
    }
}
