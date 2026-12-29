//! CORS token validation, disabled entries, and recovery on the shared topology.

use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::ScenarioCtx;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use anyhow::{ensure, Context, Result};
use reqwest::Method;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const NAME: &str = "cors-validation-dynamic";
const NS: &str = "edgion-default";
const ORIGIN: &str = "https://app.example.com";
const METHODS: &str = "PROPFIND, custom-Method, GET";
const HEADERS: &str = "X-Custom_Header,\tX-Second";
const EXPOSE: &str = "X-Count, X-Count,";

#[derive(Clone, Copy)]
enum Phase {
    Absent,
    Valid,
    Invalid(&'static str),
    InvalidConfig,
    MergedRegex,
    ConditionRegex,
    InvalidConditionRegex,
    Disabled,
}

fn plugin(phase: Phase) -> Value {
    let mut config = json!({
        "allowOrigins": ORIGIN,
        "allowCredentials": true,
        "allowMethods": METHODS,
        "allowHeaders": HEADERS,
        "exposeHeaders": EXPOSE
    });
    match phase {
        Phase::Invalid(field) => config[field] = json!("Bad Name"),
        Phase::InvalidConfig => config["allowCredentials"] = json!({"invalid": true}),
        Phase::MergedRegex => {
            config["allowCredentials"] = json!(false);
            config["allowOriginsByRegex"] = json!([r"(?P<sub>[a-z]+)\.example\.com", r"(?P<sub>[a-z]+)\.example\.org"]);
        }
        Phase::Disabled => config["allowMethods"] = json!("Bad Name"),
        _ => {}
    }
    let mut resource = json!({
        "apiVersion": "edgion.io/v1", "kind": "EdgionPlugins",
        "metadata": {"name": NAME, "namespace": NS},
        "spec": {"requestPlugins": [{
            "type": "Cors", "enable": !matches!(phase, Phase::Disabled), "config": config
        }]}
    });
    let mut condition = json!({"type": "keyMatch", "key": {"type": "method"}});
    match phase {
        // Only GET skips CORS. The second pattern must remain case-sensitive for OPTIONS.
        Phase::ConditionRegex => condition["regex"] = json!(["(?i)^get$", "^options$"]),
        Phase::InvalidConditionRegex => {
            // Keep the payload valid even after compilation clears the bad regex.
            // A matching exact value must never hide the regex failure.
            condition["values"] = json!(["GET"]);
            condition["regex"] = json!(["(GET", "OPTIONS)"]);
        }
        _ => return resource,
    }
    resource["spec"]["requestPlugins"][0]["conditions"] = json!({
        "skip": {"allOf": [condition]}
    });
    resource
}

async fn check(ctx: &TestContext, phase: Phase) -> Result<()> {
    if !matches!(phase, Phase::Absent) {
        let mut request = ctx
            .http_client
            .get(format!(
                "{}/configserver/EdgionPlugins?namespace={NS}&name={NAME}",
                ctx.admin_api_url()
            ))
            .timeout(Duration::from_secs(3));
        if let Some(token) = &ctx.admin_token {
            request = request.bearer_auth(token);
        }
        let body: Value = request.send().await?.error_for_status()?.json().await?;
        ensure!(body["success"] == true, "Controller resource lookup failed");
        let resource = &body["data"];
        let expected = plugin(phase);
        let entry = &resource["spec"]["requestPlugins"][0];
        let expected_entry = &expected["spec"]["requestPlugins"][0];
        ensure!(
            entry["enable"].as_bool().unwrap_or(true) == expected_entry["enable"].as_bool().unwrap_or(true),
            "Controller has a different enable state"
        );
        for field in ["regex", "values"] {
            let path = format!("/conditions/skip/allOf/0/{field}");
            ensure!(
                entry.pointer(&path) == expected_entry.pointer(&path),
                "Controller has a different skip {field} list"
            );
        }
        if matches!(phase, Phase::InvalidConfig) {
            ensure!(
                entry["type"] == "InvalidConfig" && entry["config"] == json!({"pluginType":"Cors"}),
                "Controller did not publish the invalid config marker"
            );
        } else {
            for field in ["allowMethods", "allowHeaders", "exposeHeaders", "allowOriginsByRegex"] {
                ensure!(
                    entry["config"][field] == expected_entry["config"][field],
                    "Controller has a different {field}"
                );
            }
        }
        let accepted = crate::dynamic::status::conditions(resource)?
            .iter()
            .find(|c| c["type"] == "Accepted")
            .context("missing Accepted condition")?;
        let invalid = matches!(
            phase,
            Phase::Invalid(_) | Phase::InvalidConfig | Phase::MergedRegex | Phase::InvalidConditionRegex
        );
        if let Some(generation) = resource["metadata"]["generation"].as_i64() {
            ensure!(accepted["observedGeneration"] == generation, "stale Accepted condition");
        }
        ensure!(
            accepted["status"] == if invalid { "False" } else { "True" },
            "unexpected Accepted condition: {accepted}"
        );
        if let Phase::Invalid(field) = phase {
            ensure!(accepted["reason"] == "Invalid", "unexpected invalid reason");
            ensure!(
                accepted["message"]
                    .as_str()
                    .is_some_and(|message| message.contains(field)),
                "missing field diagnostic"
            );
        } else if matches!(phase, Phase::InvalidConfig) {
            ensure!(
                accepted["reason"] == "Invalid"
                    && accepted["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("requestPlugins[0]")),
                "missing indexed config error"
            );
        } else if matches!(phase, Phase::MergedRegex) {
            ensure!(accepted["reason"] == "Invalid", "unexpected invalid reason");
            ensure!(
                accepted["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("allow_origins_by_regex item 2")),
                "missing merged-regex diagnostic"
            );
        } else if matches!(phase, Phase::InvalidConditionRegex) {
            ensure!(
                accepted["reason"] == "Invalid"
                    && accepted["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("conditions regex:") && m.contains("item 1")),
                "missing condition regex diagnostic"
            );
        }
    }

    for method in [Method::GET, Method::OPTIONS] {
        if matches!(phase, Phase::Absent | Phase::Disabled) && method == Method::OPTIONS {
            continue;
        }
        let preflight = method == Method::OPTIONS;
        let mut request = ctx
            .http_client
            .request(method, format!("{}/echo", ctx.http_url()))
            .header("host", "cors-validation-dynamic.example.com")
            .header("origin", ORIGIN)
            .timeout(Duration::from_secs(3));
        if preflight {
            request = request.header("access-control-request-method", "custom-Method");
        }
        let response = request.send().await?;
        let expected = match phase {
            Phase::Absent => 404,
            Phase::Invalid(_) | Phase::InvalidConfig | Phase::MergedRegex | Phase::InvalidConditionRegex => 500,
            Phase::Valid | Phase::ConditionRegex if preflight => 204,
            _ => 200,
        };
        ensure!(
            response.status().as_u16() == expected,
            "expected {expected}, got {}",
            response.status()
        );
        let headers = response.headers();
        if matches!(phase, Phase::Valid) || (matches!(phase, Phase::ConditionRegex) && preflight) {
            for (name, expected) in [
                ("access-control-allow-origin", ORIGIN),
                ("access-control-allow-credentials", "true"),
                ("access-control-expose-headers", EXPOSE),
            ] {
                ensure!(
                    headers.get(name).and_then(|v| v.to_str().ok()) == Some(expected),
                    "unexpected {name}"
                );
            }
            for (name, value) in [
                ("access-control-allow-methods", METHODS),
                ("access-control-allow-headers", HEADERS),
            ] {
                let expected = preflight.then_some(value);
                ensure!(
                    headers.get(name).and_then(|v| v.to_str().ok()) == expected,
                    "unexpected {name}"
                );
            }
        } else {
            ensure!(
                !headers.contains_key("access-control-allow-origin"),
                "inactive/invalid CORS emitted an allow header"
            );
        }
    }
    Ok(())
}

struct Suite(Phase);
impl TestSuite for Suite {
    fn name(&self) -> &str {
        "CorsValidation"
    }
    fn port_key(&self) -> Option<&str> {
        Some("EdgionPlugins")
    }
    fn test_cases(&self) -> Vec<TestCase> {
        let phase = self.0;
        vec![TestCase::new(
            "cors_validation_generation",
            "Check status, wire values and fail-closed behavior",
            move |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    match check(&ctx, phase).await {
                        Ok(()) => TestResult::passed(start.elapsed()),
                        Err(error) => TestResult::failed(start.elapsed(), format!("{error:#}")),
                    }
                })
            },
        )]
    }
}

static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "absent",
        factory: || Box::new(Suite(Phase::Absent)),
    },
    PhaseSuite {
        name: "valid",
        factory: || Box::new(Suite(Phase::Valid)),
    },
    PhaseSuite {
        name: "admin_rejected",
        factory: || Box::new(Suite(Phase::Valid)),
    },
    PhaseSuite {
        name: "invalid_config",
        factory: || Box::new(Suite(Phase::InvalidConfig)),
    },
    PhaseSuite {
        name: "methods",
        factory: || Box::new(Suite(Phase::Invalid("allowMethods"))),
    },
    PhaseSuite {
        name: "headers",
        factory: || Box::new(Suite(Phase::Invalid("allowHeaders"))),
    },
    PhaseSuite {
        name: "expose",
        factory: || Box::new(Suite(Phase::Invalid("exposeHeaders"))),
    },
    PhaseSuite {
        name: "merged_regex",
        factory: || Box::new(Suite(Phase::MergedRegex)),
    },
    PhaseSuite {
        name: "condition_regex",
        factory: || Box::new(Suite(Phase::ConditionRegex)),
    },
    PhaseSuite {
        name: "invalid_condition_regex",
        factory: || Box::new(Suite(Phase::InvalidConditionRegex)),
    },
    PhaseSuite {
        name: "disabled",
        factory: || Box::new(Suite(Phase::Disabled)),
    },
];

async fn cleanup(ctx: &ScenarioCtx) -> Result<()> {
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    let mut errors = Vec::new();
    for kind in ["HTTPRoute", "EdgionPlugins"] {
        match client.delete(kind, Some(NS), NAME).await {
            Ok(response) if response.status().is_success() || response.status().as_u16() == 404 => {}
            Ok(response) => errors.push(format!("{kind}: {}", response.status())),
            Err(error) => errors.push(format!("{kind}: {error}")),
        }
    }
    ensure!(errors.is_empty(), "cleanup failed: {}", errors.join("; "));
    ctx.wait_phase(SCENARIO, "absent", Duration::from_secs(20)).await
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        let result = async {
            cleanup(&ctx).await?;
            ctx.apply_dir("initial").await?;
            let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
            for (name, phase) in [
                ("valid", Phase::Valid),
                ("invalid_config", Phase::InvalidConfig),
                ("valid", Phase::Valid),
                ("methods", Phase::Invalid("allowMethods")),
                ("headers", Phase::Invalid("allowHeaders")),
                ("expose", Phase::Invalid("exposeHeaders")),
                ("merged_regex", Phase::MergedRegex),
                ("disabled", Phase::Disabled),
                ("valid", Phase::Valid),
                ("condition_regex", Phase::ConditionRegex),
                ("invalid_condition_regex", Phase::InvalidConditionRegex),
                ("condition_regex", Phase::ConditionRegex),
                ("valid", Phase::Valid),
            ] {
                if matches!(phase, Phase::InvalidConfig) {
                    let malformed = serde_saphyr::to_string(&plugin(phase))?;
                    let response = client
                        .update("EdgionPlugins", Some(NS), NAME, malformed.clone())
                        .await?;
                    ensure!(
                        response.status().as_u16() == 400,
                        "Admin accepted an undecodable config"
                    );
                    // Once the previous configuration is verified, the Kubernetes runner
                    // patches the persisted resource directly at this phase barrier.
                    ctx.wait_phase(SCENARIO, "admin_rejected", Duration::from_secs(20))
                        .await?;
                    if std::env::var("EDGION_TEST_K8S_MODE").as_deref() != Ok("true") {
                        let work_dir =
                            std::env::var_os("EDGION_WORK_DIR").context("missing integration work directory")?;
                        let path = std::path::Path::new(&work_dir)
                            .join("config")
                            .join(NS)
                            .join(format!("EdgionPlugins_{NS}_{NAME}.yaml"));
                        ensure!(path.is_file(), "missing scenario-owned plugin source");
                        let pending = path.with_extension("pending");
                        tokio::fs::write(&pending, malformed).await?;
                        tokio::fs::rename(pending, &path).await?;
                    }
                    ctx.wait_phase(SCENARIO, name, Duration::from_secs(30)).await?;
                    continue;
                }
                crate::dynamic::apply::apply_yaml_documents(
                    &client,
                    &ctx.resolve("phase.yaml"),
                    &serde_saphyr::to_string(&plugin(phase))?,
                )
                .await?;
                ctx.wait_phase(SCENARIO, name, Duration::from_secs(20)).await?;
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
    id: "CorsValidation",
    conf_path: "EdgionPlugins/Cors/DynamicTest",
    run,
    phases: PHASES,
};
