//! EGC policy migration on the existing Controller/Gateway processes.

use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::ScenarioCtx;
use crate::framework::{TestCase, TestResult, TestSuite};
use crate::suites::plugin_policy::{
    gateway_objects, policy_http_url, udp_echo, udp_socket, withdrawn_http, AbsentSuite, Outcome, PolicySuite,
};

macro_rules! suite {
    ($name:ident, $a:expr, $invalid:expr) => {
        fn $name() -> Box<dyn TestSuite> {
            Box::new(PolicySuite {
                a: $a,
                b: Outcome::Allowed,
                invalid_sources: $invalid,
            })
        }
    };
}
suite!(allowed, Outcome::Allowed, false);
suite!(local, Outcome::LocalAttachment, false);
suite!(foreign, Outcome::ForeignAttachment, false);
suite!(blocked, Outcome::Block(451), false);
suite!(changed_status, Outcome::Block(429), false);
suite!(bypassed, Outcome::Bypass, false);
suite!(invalid_blocked, Outcome::Block(451), true);
suite!(invalid_bypassed, Outcome::Bypass, true);
suite!(missing, Outcome::MissingConfig, false);
suite!(retargeted, Outcome::Retargeted, false);
fn absent() -> Box<dyn TestSuite> {
    Box::new(AbsentSuite)
}

static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "invalid-trust",
        factory: || Box::new(TrustPolicyProbe(500)),
    },
    PhaseSuite {
        name: "bypass-trust",
        factory: || Box::new(TrustPolicyProbe(401)),
    },
    PhaseSuite {
        name: "clean",
        factory: absent,
    },
    PhaseSuite {
        name: "initial",
        factory: allowed,
    },
    PhaseSuite {
        name: "block",
        factory: blocked,
    },
    PhaseSuite {
        name: "status-change",
        factory: changed_status,
    },
    PhaseSuite {
        name: "bypass",
        factory: bypassed,
    },
    PhaseSuite {
        name: "relaxed",
        factory: allowed,
    },
    PhaseSuite {
        name: "invalid-block",
        factory: invalid_blocked,
    },
    PhaseSuite {
        name: "invalid-bypass",
        factory: invalid_bypassed,
    },
    PhaseSuite {
        name: "recovered",
        factory: blocked,
    },
    PhaseSuite {
        name: "missing-egc",
        factory: missing,
    },
    PhaseSuite {
        name: "recreated-egc",
        factory: blocked,
    },
    PhaseSuite {
        name: "rebound",
        factory: retargeted,
    },
    PhaseSuite {
        name: "binding-restored",
        factory: blocked,
    },
    PhaseSuite {
        name: "local-attachment",
        factory: local,
    },
    PhaseSuite {
        name: "foreign-attachment",
        factory: foreign,
    },
];

async fn phase(ctx: &ScenarioCtx, name: &str) -> Result<()> {
    ctx.wait_phase(SCENARIO, name, Duration::from_secs(30)).await
}

struct TrustPolicyProbe(u16);

impl TestSuite for TrustPolicyProbe {
    fn name(&self) -> &str {
        "PluginPolicyTrust"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        let expected_a = self.0;
        vec![TestCase::new(
            "conditional_auth",
            "Only class A bypasses HeaderCertAuth",
            move |ctx| {
                Box::pin(async move {
                    let started = std::time::Instant::now();
                    for (label, port, expected) in [("a", 58330, expected_a), ("b", 58332, 500)] {
                        let response = ctx
                            .http_client
                            .get(policy_http_url(&ctx.target_host, port, "/mock"))
                            .header("host", format!("pp-{label}.example.com"))
                            .header("authorization", "Basic !!!")
                            .timeout(Duration::from_secs(3))
                            .send()
                            .await;
                        let response = match response {
                            Ok(response) => response,
                            Err(error) => return TestResult::failed(started.elapsed(), error.to_string()),
                        };
                        if response.status() != expected
                            || (expected == 401 && !response.headers().contains_key("www-authenticate"))
                        {
                            return TestResult::failed(
                                started.elapsed(),
                                format!("pp-{label}: expected {expected}, got {}", response.status()),
                            );
                        }
                    }
                    TestResult::passed(started.elapsed())
                })
            },
        )]
    }
}

async fn check_trust_policy(ctx: &ScenarioCtx) -> Result<()> {
    // Reuse the suite's unrelated TEST-NET range. A real client outside it must run BasicAuth.
    apply_value(
        ctx,
        json!({
            "apiVersion":"edgion.io/v1", "kind":"EdgionPlugins",
            "metadata":{"namespace":"edgion-test","name":"pp-mock"},
            "spec":{"requestPlugins":[
                {"type":"HeaderCertAuth","config":{"mode":"Header","caSecretRefs":[{"name":"pp-ca"}]}},
                {"type":"BasicAuth","config":{"anonymous":"guest","authFailureDelayMs":0},
                 "conditions":{"run":{"allOf":[{"type":"remoteIpMatch","negate":true,
                     "ipRefs":[{"name":"acl-pp-stream-deny-79a0da5df8"}]}]}}}
            ]}
        }),
    )
    .await?;
    phase(ctx, "invalid-trust").await?;
    let mut config: serde_json::Value = edgion_resources::yaml::from_str(
        &tokio::fs::read_to_string(ctx.resolve("initial/EdgionGatewayConfig_pp-a.yaml")).await?,
    )?;
    config["spec"]["pluginPolicy"] = json!({"deny":[{"name":"http/HeaderCertAuth","action":"bypass"}]});
    apply_value(ctx, config).await?;
    phase(ctx, "bypass-trust").await?;
    policy(ctx, None, 503).await?;
    phase(ctx, "invalid-trust").await?;
    ctx.apply_dir("initial/EdgionPlugins_pp-mock.yaml").await?;
    phase(ctx, "relaxed").await
}

// The Controller may admit either owner first, but the shared socket must
// never serve two distinct physical config targets.
async fn check_shared_origin(ctx: &ScenarioCtx, port: u16) -> Result<()> {
    use super::shared_http_policy_admission::listener_condition;
    let gateways = gateway_objects(&ctx.test_ctx, "gateway").await?;
    let mut admitted = 0;
    for name in ["pp-a", "pp-b"] {
        let gateway = gateways
            .iter()
            .find(|g| g["metadata"]["namespace"] == "edgion-test" && g["metadata"]["name"] == name)
            .with_context(|| format!("missing Gateway {name}"))?;
        let accepted = listener_condition(gateway, "origin", "Accepted")?;
        let programmed = listener_condition(gateway, "origin", "Programmed")?;
        let expected = if accepted["status"] == "True" {
            ensure!(programmed["status"] == "True", "{name} origin not programmed");
            admitted += 1;
            200
        } else {
            ensure!(
                accepted["status"] == "False"
                    && accepted["reason"] == "SharedListenerPolicyConflict"
                    && programmed["status"] == "False",
                "{name} expected config target conflict"
            );
            404
        };
        let response = ctx
            .test_ctx
            .http_client
            .get(policy_http_url(&ctx.test_ctx.target_host, port, "/headers"))
            .header("host", format!("{name}.example.com"))
            .timeout(Duration::from_secs(3))
            .send()
            .await?;
        ensure!(
            response.status() == expected,
            "{name} origin expected {expected}, got {}",
            response.status()
        );
    }
    ensure!(admitted == 1, "expected one shared origin owner, got {admitted}");
    Ok(())
}

async fn check_origin_trust(ctx: &ScenarioCtx) -> Result<()> {
    let port = crate::port_config::PortConfig::load()
        .map_err(anyhow::Error::msg)?
        .require_port("PluginPolicy/SharedOrigin", crate::port_config::PortKind::Http)
        .map_err(anyhow::Error::msg)?;
    let address_a = ctx.target_socket_addr(58330).await?;
    let address_b = ctx.target_socket_addr(58332).await?;
    let client = || {
        reqwest::Client::builder()
            .no_proxy()
            .resolve("pp-a.example.com", address_a)
            .resolve("pp-b.example.com", address_b)
            .timeout(Duration::from_secs(3))
    };
    let clients = [
        (reqwest::Version::HTTP_11, client().http1_only().build()?),
        (reqwest::Version::HTTP_2, client().http2_prior_knowledge().build()?),
    ];
    // Change one class at a time, including revocation while its sibling
    // remains trusted. Reuse the clients across configuration generations.
    let mut owners = [("a", false, "58330"), ("b", false, "58332")];
    for (index, enabled) in [(0, true), (1, true), (0, false), (0, true), (1, false), (0, false)] {
        owners[index].1 = enabled;
        let label = owners[index].0;
        let path = ctx.resolve(&format!("initial/EdgionGatewayConfig_pp-{label}.yaml"));
        let mut config: serde_json::Value = edgion_resources::yaml::from_str(&tokio::fs::read_to_string(path).await?)?;
        if enabled {
            config["spec"]["forwardedHeaders"] =
                json!({"trustedIpRefs": [{"namespace": "edgion-test", "name": "pp-origin"}]});
        }
        apply_value(ctx, config).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let observed = async {
                check_shared_origin(ctx, port).await?;
                for (version, client) in &clients {
                    for (label, authorized, listener_port) in owners {
                        let authority = format!("pp-{label}.example.com:{listener_port}");
                        let response = client
                            .get(format!("http://{authority}/headers"))
                            .header("x-forwarded-proto", "https")
                            .header("x-forwarded-host", "public.example.com:443")
                            .header("x-forwarded-port", "443")
                            .send()
                            .await?
                            .error_for_status()?;
                        ensure!(response.version() == *version, "pp-{label} expected {version:?}");
                        let body: serde_json::Value = response.json().await?;
                        let headers = &body["headers"];
                        let (proto, host, port) = if authorized {
                            ("https", "public.example.com:443", "443")
                        } else {
                            ("http", authority.as_str(), listener_port)
                        };
                        ensure!(
                            headers["x-forwarded-proto"] == proto
                                && headers["x-forwarded-host"] == host
                                && headers["x-forwarded-port"] == port,
                            "pp-{label} {version:?} expected forwarded origin {proto}/{host}/{port}, got {}/{}/{}",
                            headers["x-forwarded-proto"],
                            headers["x-forwarded-host"],
                            headers["x-forwarded-port"]
                        );
                    }
                }
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if observed.is_ok() || tokio::time::Instant::now() >= deadline {
                observed?;
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    Ok(())
}

// Both listeners call one Webhook. The plugin returns distinct responses for
// the extracted method and fallback so the initial mock cannot satisfy a probe.
async fn wait_webhook_limits(ctx: &ScenarioCtx, expected_a: Option<u16>, unbound: bool) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let observed = async {
            if unbound {
                ensure!(
                    gateway_objects(&ctx.test_ctx, "edgiongatewayconfig")
                        .await?
                        .iter()
                        .any(|value| value["metadata"]["name"] == "pp-unbound"
                            && value["spec"]["linkSys"]["webhookMaxResponseBytes"] == 1),
                    "unbound EGC not yet visible"
                );
            }
            for (label, port, expected) in [("a", 58330, expected_a), ("b", 58332, Some(409))] {
                let Some(expected) = expected else {
                    withdrawn_http(&ctx.test_ctx, Outcome::MissingConfig).await?;
                    continue;
                };
                let response = ctx
                    .test_ctx
                    .http_client
                    .get(policy_http_url(&ctx.test_ctx.target_host, port, "/mock"))
                    .header("host", format!("pp-{label}.example.com"))
                    .timeout(Duration::from_secs(3))
                    .send()
                    .await?;
                ensure!(
                    response.status() == expected,
                    "pp-{label} Webhook expected {expected}, got {}",
                    response.status()
                );
                let body = response.text().await?;
                let marker = match expected {
                    409 => "resolved",
                    413 => "fallback",
                    _ => "",
                };
                ensure!(body == marker, "pp-{label} returned an unexpected Webhook probe body");
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if observed.is_ok() || tokio::time::Instant::now() >= deadline {
            return observed;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn check_webhook_limits(ctx: &ScenarioCtx) -> Result<()> {
    ctx.apply_dir("updates/webhook/scoped.yaml").await?;
    wait_webhook_limits(ctx, Some(409), false).await?;
    apply_value(
        ctx,
        json!({
            "apiVersion":"edgion.io/v1alpha1", "kind":"EdgionGatewayConfig",
            "metadata":{"name":"pp-a"},
            "spec":{"securityProtect":{"allowLoopbackUpstream":true},"linkSys":{"webhookMaxResponseBytes":1}}
        }),
    )
    .await?;
    wait_webhook_limits(ctx, Some(413), false).await?;
    ctx.apply_dir("updates/webhook/EdgionGatewayConfig_pp-unbound.yaml")
        .await?;
    ctx.apply_dir("initial/EdgionGatewayConfig_pp-a.yaml").await?;
    wait_webhook_limits(ctx, Some(409), true).await?;
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    client
        .delete("EdgionGatewayConfig", None, "pp-a")
        .await?
        .error_for_status()?;
    // Missing policy admission must fail closed only on the affected listener.
    wait_webhook_limits(ctx, None, true).await?;
    ctx.apply_dir("initial/EdgionGatewayConfig_pp-a.yaml").await?;
    wait_webhook_limits(ctx, Some(409), true).await?;
    ctx.apply_dir("initial/EdgionPlugins_pp-mock.yaml").await?;
    phase(ctx, "relaxed").await
}

async fn apply_value(ctx: &ScenarioCtx, value: serde_json::Value) -> Result<()> {
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    crate::dynamic::apply::apply_yaml_documents(
        &client,
        &ctx.resolve("generated-phase.yaml"),
        &serde_saphyr::to_string(&value)?,
    )
    .await
}

// Only class A changes. Both namespaces have permissive targets with identical
// names, so accepting the foreign key or falling back to the local key fails the test.
async fn attach_plugins(ctx: &ScenarioCtx, namespace: &str) -> Result<()> {
    for owner in [
        "Gateway_pp-a",
        "TCPRoute_pp-a",
        "UDPRoute_pp-a",
        "TLSRoute_pp-a-terminate",
        "TLSRoute_pp-a-passthrough",
    ] {
        let path = ctx.resolve(&format!("initial/{owner}.yaml"));
        let mut value: serde_json::Value = edgion_resources::yaml::from_str(&tokio::fs::read_to_string(path).await?)?;
        let (annotation, name) = if owner == "Gateway_pp-a" {
            ("edgion.io/edgion-plugins", "pp-response")
        } else {
            ("edgion.io/edgion-stream-plugins", "pp-stream")
        };
        value["metadata"]["annotations"][annotation] = json!(format!("{namespace}/{name}"));
        apply_value(ctx, value).await?;
    }
    Ok(())
}

async fn policy(ctx: &ScenarioCtx, action: Option<&str>, status: u16) -> Result<()> {
    let mut value: serde_json::Value = edgion_resources::yaml::from_str(
        &tokio::fs::read_to_string(ctx.resolve("initial/EdgionGatewayConfig_pp-a.yaml")).await?,
    )?;
    if let Some(action) = action {
        value["spec"]["pluginPolicy"] = json!({
            "blockStatus": status,
            "deny": (["http/Mock", "http/ResponseHeaderModifier", "http/BandwidthLimit", "stream/IpRestriction", "tls-route/IpRestriction"]
                .into_iter().map(|name| json!({"name": name, "action": action})).collect::<Vec<_>>())
        });
    }
    apply_value(ctx, value).await
}

const INVALID_SOURCE_TARGETS: &[(&str, &str, &str)] = &[
    (
        "EdgionPlugins_pp-dsl.yaml",
        "/spec/requestPlugins/1/config/source",
        "let invalid =",
    ),
    (
        "EdgionConfigData_pp-waf-policy.yaml",
        "/spec/data/config/profiles/baseline/bundleRefs/0/expectedDigest",
        "0000000000000000000000000000000000000000000000000000000000000000",
    ),
];

fn invalidate_source(input: &str, pointer: &str, invalid: &str) -> Result<serde_json::Value> {
    let mut value: serde_json::Value = edgion_resources::yaml::from_str(input)?;
    let target = value
        .pointer_mut(pointer)
        .with_context(|| format!("fixture missing {pointer}"))?;
    ensure!(target.is_string(), "fixture {pointer} must be a string");
    *target = json!(invalid);
    Ok(value)
}

async fn invalid_sources(ctx: &ScenarioCtx) -> Result<()> {
    for (file, pointer, invalid) in INVALID_SOURCE_TARGETS {
        let input = tokio::fs::read_to_string(ctx.resolve(&format!("initial/{file}"))).await?;
        let value = invalidate_source(&input, pointer, invalid)?;
        apply_value(ctx, value).await?;
    }
    Ok(())
}

async fn cleanup(ctx: &ScenarioCtx) -> Result<()> {
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    let identities = tokio::fs::read_to_string(ctx.resolve("delete/resources.txt")).await?;
    let mut failures = Vec::new();
    for identity in identities.lines().filter(|line| !line.trim().is_empty()) {
        let parts: Vec<_> = identity.split('/').collect();
        ensure!(parts.len() == 3, "invalid policy cleanup identity");
        let namespace = (!parts[1].is_empty()).then_some(parts[1]);
        match client.delete(parts[0], namespace, parts[2]).await {
            Ok(response) if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND => {}
            Ok(response) => failures.push(format!("{identity}: {}", response.status())),
            Err(error) => failures.push(format!("{identity}: {error}")),
        }
    }
    ensure!(failures.is_empty(), "policy cleanup failed: {}", failures.join("; "));
    phase(ctx, "clean").await
}

// Local shared-topology runs expose these canonical PID files. Kubernetes has
// separate Pod UID/restartCount checks in the live deployment verification.
async fn process_identity() -> Result<Option<Vec<(PathBuf, String, Vec<u8>)>>> {
    if std::env::var("EDGION_TEST_K8S_MODE").is_ok_and(|mode| matches!(mode.as_str(), "true" | "1" | "yes")) {
        return Ok(None);
    }
    let work = PathBuf::from(
        std::env::var("EDGION_WORK_DIR").context("shared topology must expose EDGION_WORK_DIR for PID checks")?,
    );
    let mut result = Vec::new();
    for role in ["controller", "gateway"] {
        let path = work.join(format!("pids/{role}.pid"));
        let pid = tokio::fs::read_to_string(&path).await?;
        ensure!(pid.trim().parse::<u32>().is_ok(), "invalid shared process PID");
        let output = tokio::process::Command::new("ps")
            .args(["-p", pid.trim(), "-o", "lstart="])
            .output()
            .await?;
        ensure!(
            output.status.success() && !output.stdout.is_empty(),
            "shared {role} process is not alive"
        );
        result.push((path, pid, output.stdout));
    }
    Ok(Some(result))
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        if !crate::suites::tls_route::tls_route_terminate_tests_enabled() {
            crate::suites::tls_route::report_terminate_deferred(
                "PluginPolicyDynamic/TLS terminate admission across both classes and all phases",
            );
        }
        let before = process_identity().await?;
        let result = async {
            // The shared harness preloads listeners before Gateway startup.
            // Reset policy and sources in place; listener recreation is a separate lifecycle.
            // Reserve all source ports before any admission. Holding these sockets
            // prevents the OS from reusing a previous phase's established session.
            let established_udp = udp_socket(&ctx.test_ctx, 58338).await?;
            let blocked_udp = udp_socket(&ctx.test_ctx, 58338).await?;
            let changed_udp = udp_socket(&ctx.test_ctx, 58338).await?;
            let bypassed_udp = udp_socket(&ctx.test_ctx, 58338).await?;
            ctx.apply_dir("initial").await?;
            phase(&ctx, "initial").await?;
            udp_echo(&established_udp, true).await?;
            {
                let transitions = async {
                    policy(&ctx, Some("block"), 451).await?;
                    phase(&ctx, "block").await?;
                    udp_echo(&blocked_udp, false).await?;
                    policy(&ctx, Some("block"), 429).await?;
                    phase(&ctx, "status-change").await?;
                    udp_echo(&changed_udp, false).await?;
                    policy(&ctx, Some("bypass"), 503).await?;
                    phase(&ctx, "bypass").await?;
                    udp_echo(&bypassed_udp, true).await
                };
                tokio::pin!(transitions);
                let mut heartbeat = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        result = &mut transitions => { result?; break; }
                        _ = heartbeat.tick() => udp_echo(&established_udp, true).await?,
                    }
                }
            }
            udp_echo(&established_udp, true).await?;
            drop((established_udp, blocked_udp, changed_udp, bypassed_udp));
            policy(&ctx, None, 503).await?;
            phase(&ctx, "relaxed").await?;
            check_trust_policy(&ctx).await?;
            check_origin_trust(&ctx).await?;
            check_webhook_limits(&ctx).await?;

            // Both classes retain real valid generations before malformed input.
            // These Admin API updates are deltas. Full/relist behavior is covered
            // by the publisher's production unit tests, without process restarts.
            invalid_sources(&ctx).await?;
            policy(&ctx, Some("block"), 451).await?;
            phase(&ctx, "invalid-block").await?;
            policy(&ctx, Some("bypass"), 503).await?;
            phase(&ctx, "invalid-bypass").await?;
            ctx.apply_dir("initial/EdgionPlugins_pp-dsl.yaml").await?;
            ctx.apply_dir("initial/EdgionConfigData_pp-waf-policy.yaml").await?;
            ctx.apply_dir("initial/EdgionPlugins_pp-waf.yaml").await?;
            policy(&ctx, Some("block"), 451).await?;
            phase(&ctx, "recovered").await?;

            let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
            client
                .delete("EdgionGatewayConfig", None, "pp-a")
                .await?
                .error_for_status()?;
            phase(&ctx, "missing-egc").await?;
            policy(&ctx, Some("block"), 451).await?;
            phase(&ctx, "recreated-egc").await?;
            let mut class: serde_json::Value = edgion_resources::yaml::from_str(
                &tokio::fs::read_to_string(ctx.resolve("initial/GatewayClass_pp-a.yaml")).await?,
            )?;
            class["spec"]["parametersRef"]["name"] = json!("pp-b");
            apply_value(&ctx, class).await?;
            phase(&ctx, "rebound").await?;
            ctx.apply_dir("initial/GatewayClass_pp-a.yaml").await?;
            phase(&ctx, "binding-restored").await?;

            policy(&ctx, None, 503).await?;
            let mut foreign: serde_json::Value = edgion_resources::yaml::from_str(
                &tokio::fs::read_to_string(ctx.resolve("initial/EdgionPlugins_pp-response.yaml")).await?,
            )?;
            foreign["metadata"]["namespace"] = json!("edgion-default");
            apply_value(&ctx, foreign).await?;
            apply_value(
                &ctx,
                json!({
                    "apiVersion": "edgion.io/v1", "kind": "EdgionStreamPlugins",
                    "metadata": {"namespace": "edgion-default", "name": "pp-stream"},
                    "spec": {"plugins": [], "tlsRoutePlugins": []}
                }),
            )
            .await?;
            attach_plugins(&ctx, "edgion-test").await?;
            phase(&ctx, "local-attachment").await?;
            attach_plugins(&ctx, "edgion-default").await?;
            phase(&ctx, "foreign-attachment").await?;
            attach_plugins(&ctx, "edgion-test").await?;
            phase(&ctx, "local-attachment").await
        }
        .await;
        let cleaned = cleanup(&ctx).await;
        let identity = process_identity().await.and_then(|after| {
            ensure!(
                before == after,
                "Controller or Gateway process identity changed during policy edits"
            );
            Ok(())
        });
        result.and(cleaned).and(identity)
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "PluginPolicyDynamic",
    conf_path: "PluginPolicy/DynamicTest",
    run,
    phases: PHASES,
};

#[cfg(test)]
mod tests {
    #[test]
    fn policy_http_urls_preserve_host_and_port() {
        for (host, expected) in [
            ("::1", "[::1]"),
            ("[::1]", "[::1]"),
            ("2001:db8::7", "[2001:db8::7]"),
            ("127.0.0.1", "127.0.0.1"),
            ("gateway.example", "gateway.example"),
        ] {
            let url = reqwest::Url::parse(&super::policy_http_url(host, 58330, "/mock")).unwrap();
            assert_eq!(url.host_str(), Some(expected));
            assert_eq!(url.port(), Some(58330));
            assert_eq!(url.path(), "/mock");
            assert_eq!(
                super::policy_http_url(host, 12001, ""),
                format!("http://{expected}:12001")
            );
        }
    }

    #[test]
    fn invalid_source_targets_match_current_fixtures() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("integration/conf/PluginPolicy/DynamicTest/initial");
        for (file, pointer, invalid) in super::INVALID_SOURCE_TARGETS {
            let input = std::fs::read_to_string(root.join(file)).unwrap();
            let original: serde_json::Value = edgion_resources::yaml::from_str(&input).unwrap();
            let changed = super::invalidate_source(&input, pointer, invalid).unwrap();
            assert_ne!(original.pointer(pointer), changed.pointer(pointer), "{file}");
            assert_eq!(
                changed.pointer(pointer).and_then(serde_json::Value::as_str),
                Some(*invalid)
            );
        }
        assert!(super::invalidate_source("{}", "/missing/0", "invalid").is_err());
    }

    #[test]
    fn webhook_policy_fixtures_validate() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for tree in ["integration", "k8s"] {
            let path = root
                .join(tree)
                .join("conf/PluginPolicy/DynamicTest/updates/webhook/scoped.yaml");
            let input = std::fs::read_to_string(path).unwrap();
            let (link, plugin) = input.split_once("\n---\n").unwrap();
            let link: edgion_resources::resources::link_sys::LinkSys = edgion_resources::yaml::from_str(link).unwrap();
            let plugin: edgion_resources::EdgionPlugins = edgion_resources::yaml::from_str(plugin).unwrap();
            let errors = link.validate_config();
            assert!(errors.is_empty(), "{tree}: {errors:?}");
            let errors = plugin.validate_plugins();
            assert!(errors.is_empty(), "{tree}: {errors:?}");
        }
    }

    #[test]
    fn phase_fixtures_use_real_schema_validation() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("integration/conf/PluginPolicy/DynamicTest/initial");
        for name in ["mock", "dsl", "waf", "response", "body", "async"] {
            let input = std::fs::read_to_string(root.join(format!("EdgionPlugins_pp-{name}.yaml"))).unwrap();
            let mut resource: edgion_resources::EdgionPlugins = edgion_resources::yaml::from_str(&input).unwrap();
            if name == "waf" {
                use edgion_resources::resources::edgion_config_data::{WafPolicyData, WafRuleBundleData};
                use edgion_resources::resources::edgion_plugins::plugin_configs::ResolvedWafBundle;

                let read_fixture = |name: &str| -> serde_json::Value {
                    edgion_resources::yaml::from_str(&std::fs::read_to_string(root.join(name)).unwrap()).unwrap()
                };
                let policy = read_fixture("EdgionConfigData_pp-waf-policy.yaml");
                let bundle = read_fixture("EdgionConfigData_pp-waf-rules.yaml");
                let namespace = resource.metadata.namespace.as_deref().unwrap();
                let waf = resource.spec.waf.as_mut().unwrap();
                assert_eq!(waf.policy_ref.name, policy["metadata"]["name"].as_str().unwrap());
                assert_eq!(waf.policy_ref.namespace.as_deref().unwrap_or(namespace), namespace);
                assert_eq!(policy["metadata"]["namespace"], namespace);
                assert_eq!(policy["spec"]["data"]["type"], "WafPolicy");
                assert_eq!(bundle["spec"]["data"]["type"], "WafRuleBundle");
                let policy: WafPolicyData = serde_json::from_value(policy["spec"]["data"]["config"].clone()).unwrap();
                assert_eq!(policy.default_profile, "baseline");
                assert!(waf.active_profile.is_none());
                assert!(waf.active_profile_ref.is_none());
                let references = &policy.profiles[&policy.default_profile].bundle_refs;
                assert_eq!(references.len(), 1);
                let reference = &references[0];
                assert!(!reference.optional);
                assert_eq!(reference.target.name, bundle["metadata"]["name"].as_str().unwrap());
                assert_eq!(reference.target.namespace.as_deref().unwrap_or(namespace), namespace);
                assert_eq!(bundle["metadata"]["namespace"], namespace);
                let data: WafRuleBundleData = serde_json::from_value(bundle["spec"]["data"]["config"].clone()).unwrap();
                let digest = data.compute_digest();
                assert_eq!(data.digest.as_deref(), Some(digest.as_str()));
                assert_eq!(reference.expected_digest.as_deref(), Some(digest.as_str()));
                // Schema validation consumes the Controller-resolved projection,
                // so resolve the real sibling fixtures rather than inline rules.
                waf.owner_namespace = Some(namespace.into());
                waf.selected_profile = Some(policy.default_profile.clone());
                waf.resolved_ref_indices = vec![0];
                waf.resolved_bundles = Some(vec![ResolvedWafBundle {
                    identity: format!("{namespace}/{}", reference.target.name),
                    digest,
                    data,
                }]);
                waf.resolved_policy = Some(policy);
            }
            let errors = resource.validate_plugins();
            if name == "async" {
                assert!(
                    !errors.is_empty(),
                    "the unsupported fourth-stage control must be invalid"
                );
            } else {
                assert!(errors.is_empty(), "{name}: {errors:?}");
            }
        }
    }
}
