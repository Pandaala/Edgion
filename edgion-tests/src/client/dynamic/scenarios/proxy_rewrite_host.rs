//! Host allowlist updates, invalid static Host and URI rejection, and recovery.

use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::ScenarioCtx;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::suites::status::helpers::fetch_resource_status;
use anyhow::{ensure, Result};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum HostSuite {
    Absent,
    Allowed(&'static str),
    Invalid { field: &'static str, value: &'static str },
}

impl HostSuite {
    async fn check_status(self, ctx: &TestContext) -> Result<()> {
        let (field, value) = match self {
            Self::Absent => return Ok(()),
            Self::Allowed(host) => ("hostFromHeader", host),
            Self::Invalid { field, value } => (field, value),
        };
        let resource = fetch_resource_status(ctx, "EdgionPlugins", "edgion-default", "proxy-host-from-header")
            .await
            .map_err(anyhow::Error::msg)?;
        // Both allowlists are Accepted, so match the phase in the same Controller snapshot.
        let config = &resource["spec"]["requestPlugins"][0]["config"];
        let expected = if matches!(self, Self::Allowed(_)) {
            ensure!(
                config[field]["allowRegex"] == value.replace('.', r"\."),
                "waiting for the expected Host allowlist"
            );
            "True"
        } else {
            ensure!(config[field] == value, "waiting for the invalid {field} setting");
            "False"
        };
        let generation = resource["metadata"]["generation"].as_i64();
        let accepted = crate::dynamic::status::conditions(&resource)?
            .iter()
            .find(|condition| condition["type"] == "Accepted")
            .ok_or_else(|| anyhow::anyhow!("missing Accepted condition"))?;
        ensure!(
            accepted["status"] == expected
                && generation.is_none_or(|current| accepted["observedGeneration"].as_i64() == Some(current)),
            "expected current Accepted={expected} for ProxyRewrite {field}"
        );
        if matches!(self, Self::Invalid { .. }) {
            let diagnostic = format!("requestPlugins[0] (ProxyRewrite): {field} must ");
            ensure!(
                accepted["reason"] == "Invalid"
                    && accepted["message"]
                        .as_str()
                        .is_some_and(|message| message.contains(&diagnostic)),
                "expected the {field} validation error"
            );
        }
        Ok(())
    }
}

impl TestSuite for HostSuite {
    fn name(&self) -> &str {
        "ProxyRewriteHostDynamic"
    }

    fn port_key(&self) -> Option<&str> {
        Some("EdgionPlugins")
    }

    fn test_cases(&self) -> Vec<TestCase> {
        let phase = *self;
        vec![TestCase::new(
            "host_allowlist",
            "Verify forwarded Host and fail-closed inputs after reload",
            move |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let result: Result<()> = async {
                        phase.check_status(&ctx).await?;
                        for values in [
                            vec![],
                            vec![""],
                            vec!["api.internal"],
                            vec!["admin.internal"],
                            vec!["api.internal.evil"],
                            vec!["user@api.internal"],
                            vec!["api.internal", "api.internal"],
                        ] {
                            let mut request = ctx
                                .http_client
                                .get(format!("{}/echo", ctx.http_url()))
                                .header("host", "proxy-host-from-header.example.com");
                            for value in &values {
                                request = request.header("x-backend-host", *value);
                            }
                            let response = request.send().await?;
                            let expected = match phase {
                                HostSuite::Absent => 404,
                                HostSuite::Invalid { .. } => 500,
                                HostSuite::Allowed(host) if values == [host] => 200,
                                HostSuite::Allowed(_) => 400,
                            };
                            ensure!(
                                response.status().as_u16() == expected,
                                "input {values:?}: expected {expected}, got {}",
                                response.status()
                            );
                            if expected == 200 {
                                let body = response.text().await?;
                                let echoed = body.lines().find_map(|line| {
                                    let (name, value) = line.trim().split_once(':')?;
                                    name.eq_ignore_ascii_case("host").then_some(value.trim())
                                });
                                ensure!(
                                    echoed == values.first().copied(),
                                    "origin Host differs from selected input"
                                );
                            }
                        }
                        Ok(())
                    }
                    .await;
                    match result {
                        Ok(()) => TestResult::passed(start.elapsed()),
                        Err(error) => TestResult::failed(start.elapsed(), error.to_string()),
                    }
                })
            },
        )
        .with_timeout(Duration::from_secs(15))]
    }
}

fn absent() -> Box<dyn TestSuite> {
    Box::new(HostSuite::Absent)
}
fn initial() -> Box<dyn TestSuite> {
    Box::new(HostSuite::Allowed("api.internal"))
}
fn updated() -> Box<dyn TestSuite> {
    Box::new(HostSuite::Allowed("admin.internal"))
}

static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "absent",
        factory: absent,
    },
    PhaseSuite {
        name: "initial",
        factory: initial,
    },
    PhaseSuite {
        name: "updated",
        factory: updated,
    },
    PhaseSuite {
        name: "invalid",
        factory: || {
            Box::new(HostSuite::Invalid {
                field: "host",
                value: "bad host",
            })
        },
    },
    PhaseSuite {
        name: "invalid-brackets",
        factory: || {
            Box::new(HostSuite::Invalid {
                field: "host",
                value: "[invalid]:443",
            })
        },
    },
    PhaseSuite {
        name: "invalid-uri",
        factory: || {
            Box::new(HostSuite::Invalid {
                field: "uri",
                value: "/bad path/$arg_",
            })
        },
    },
    PhaseSuite {
        name: "invalid-uri-prefix",
        factory: || {
            Box::new(HostSuite::Invalid {
                field: "uri",
                value: "$arg_prefix-v1/users",
            })
        },
    },
];

async fn cleanup(ctx: &ScenarioCtx) -> Result<()> {
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    for kind in ["HTTPRoute", "EdgionPlugins"] {
        let response = client
            .delete(kind, Some("edgion-default"), "proxy-host-from-header")
            .await?;
        ensure!(
            response.status().is_success() || response.status().as_u16() == 404,
            "Host fixture cleanup failed: {}",
            response.status()
        );
    }
    ctx.wait_phase(SCENARIO, "absent", Duration::from_secs(20)).await
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        let result = async {
            cleanup(&ctx).await?;
            ctx.apply_dir("initial/").await?;
            ctx.wait_phase(SCENARIO, "initial", Duration::from_secs(20)).await?;
            ctx.apply_dir("updates/").await?;
            ctx.wait_phase(SCENARIO, "updated", Duration::from_secs(20)).await?;
            for phase in ["invalid", "invalid-brackets", "invalid-uri", "invalid-uri-prefix"] {
                ctx.apply_dir(&format!("updates/{phase}/")).await?;
                ctx.wait_phase(SCENARIO, phase, Duration::from_secs(20)).await?;
                ctx.apply_dir("initial/").await?;
                ctx.wait_phase(SCENARIO, "initial", Duration::from_secs(20)).await?;
            }
            Ok(())
        }
        .await;
        let cleanup = cleanup(&ctx).await;
        match (result, cleanup) {
            (Ok(()), cleanup) => cleanup,
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(cleanup)) => Err(anyhow::anyhow!("{error:#}; cleanup also failed: {cleanup:#}")),
        }
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "ProxyRewriteHostDynamic",
    conf_path: "EdgionPlugins/ProxyRewrite/DynamicTest",
    run,
    phases: PHASES,
};
