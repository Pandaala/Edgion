//! D0065: RegionRoute validation over generic ingest, conf_sync, traffic, and management HTTP.
//! The scenario owns only rrv-* resources and reuses the shared EdgionPlugins listener.

use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::ScenarioCtx;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const NS: &str = "edgion-test";
const OVERLAY: &str = "rrv-overlay";
const CONSUMERS: [&str; 2] = ["rrv-small", "rrv-large"];
const TIMEOUT: Duration = Duration::from_secs(20);
const HOP_HEADER: &str = "X-Edgion-Region-Hop";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Absent,
    Initial,
    Replacement,
    Overlap,
    SmallModulo,
    BothModulos,
    MalformedEndpoint,
    SelfTarget,
    MissingTarget,
    Cycle,
    Empty,
    Missing,
    Disabled,
    WrongType,
    Unsupported,
    Omitted,
    OneHop,
    Chain,
    DefaultHops,
    TwoHops,
    UnlimitedHops,
}

fn region(name: &str, low: u16, high: u16, port: u16) -> Value {
    json!({"name": name, "hashRange": [low, high],
        "backendEndpoint": format!("{}:{port}", backend_ip()), "tls": false})
}

fn k8s_mode() -> bool {
    std::env::var("EDGION_TEST_K8S_MODE")
        .is_ok_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
}

fn backend_ip() -> String {
    if k8s_mode() {
        std::env::var("EDGION_TEST_REGION_BACKEND_IP")
            .expect("Kubernetes RegionRoute backend IP must be discovered by the harness")
    } else {
        "127.0.0.1".to_string()
    }
}

impl Phase {
    fn resource(self) -> Option<Value> {
        if matches!(self, Self::Absent | Self::Missing) {
            return None;
        }
        let mut regions = json!([
            region("a", 0, 29, 30001),
            region("b", 30, 59, 30002),
            region("c", 60, 99, 30003),
        ]);
        match self {
            Self::Replacement => {
                regions[0]["hashRange"] = json!([30, 59]);
                regions[1]["hashRange"] = json!([0, 29]);
            }
            Self::Overlap => regions[1]["hashRange"] = json!([29, 59]),
            Self::SmallModulo => regions[2]["hashRange"] = json!([60, 999]),
            Self::BothModulos => regions[2]["hashRange"] = json!([60, 1000]),
            Self::MalformedEndpoint => regions[2]["backendEndpoint"] = json!(format!("{}:bad", backend_ip())),
            Self::SelfTarget => regions[0]["failoverTo"] = json!("a"),
            Self::MissingTarget => regions[0]["failoverTo"] = json!("missing"),
            Self::Cycle => {
                regions[0]["failoverTo"] = json!("b");
                regions[1]["failoverTo"] = json!("a");
            }
            Self::Empty => regions = json!([]),
            Self::OneHop | Self::Chain => {
                regions[0]["failoverTo"] = json!("b");
                if self == Self::Chain {
                    regions[1]["failoverTo"] = json!("c");
                }
            }
            _ => {}
        }
        let data = match self {
            Self::Unsupported => json!({"type": "FutureOverlay", "config": {"discarded": true}}),
            Self::WrongType => json!({"type": "Selector", "config": {"active": "unused"}}),
            Self::Omitted => {
                json!({"type": "ClusterRegionSetting", "config": {"clusterName":"integration","regionName":"missing","regions":regions}})
            }
            _ => {
                json!({"type": "ClusterRegionSetting", "config": {"clusterName":"integration","regionName":"c","regions": regions}})
            }
        };
        Some(json!({
            "apiVersion": "edgion.io/v1", "kind": "EdgionConfigData",
            "metadata": {"name": OVERLAY, "namespace": NS},
            "spec": {"enable": self != Self::Disabled, "data": data},
        }))
    }

    fn standalone_invalid(self) -> bool {
        matches!(
            self,
            Self::Overlap
                | Self::MalformedEndpoint
                | Self::SelfTarget
                | Self::MissingTarget
                | Self::Cycle
                | Self::Empty
                | Self::Unsupported
                | Self::Omitted
        )
    }

    fn applies(self, small: bool) -> bool {
        matches!(self, Self::Initial | Self::Replacement | Self::OneHop | Self::Chain)
            || matches!(self, Self::DefaultHops | Self::TwoHops | Self::UnlimitedHops)
            || self == Self::SmallModulo && !small
    }

    fn refs_resolved(self, small: bool) -> bool {
        self.applies(small)
    }

    fn selected(self, small: bool) -> &'static str {
        if !self.applies(small) {
            "base"
        } else if matches!(self, Self::Replacement | Self::OneHop | Self::Chain) {
            "b"
        } else {
            "a"
        }
    }
}

struct PhaseSuiteImpl(Phase);

impl TestSuite for PhaseSuiteImpl {
    fn name(&self) -> &str {
        "RegionRouteValidation"
    }

    fn port_key(&self) -> Option<&str> {
        Some("EdgionPlugins")
    }

    fn test_cases(&self) -> Vec<TestCase> {
        let phase = self.0;
        vec![TestCase::new(
            "region_table_generation",
            "Assert status, published resource, effective tables, and independently observed traffic",
            move |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    match check_phase(&ctx, phase).await {
                        Ok(()) => TestResult::passed(start.elapsed()),
                        Err(error) => TestResult::failed(start.elapsed(), format!("{phase:?}: {error:#}")),
                    }
                })
            },
        )
        .with_timeout(Duration::from_secs(15))]
    }
}

// Keep the standard static phase inventory so wait_phase and K8s barriers see every transition.
macro_rules! phases {
    ($($name:ident => $phase:ident),+ $(,)?) => {
        $(fn $name() -> Box<dyn TestSuite> { Box::new(PhaseSuiteImpl(Phase::$phase)) })+
        static PHASES: &[PhaseSuite] = &[
            $(PhaseSuite { name: stringify!($name), factory: $name }),+
        ];
    };
}

phases! {
    absent => Absent, initial => Initial, replacement => Replacement,
    overlap => Overlap, small_modulo => SmallModulo, both_modulos => BothModulos,
    malformed_endpoint => MalformedEndpoint, self_target => SelfTarget,
    missing_target => MissingTarget, cycle => Cycle, empty => Empty,
    missing => Missing, disabled => Disabled, wrong_type => WrongType,
    unsupported => Unsupported, omitted => Omitted, one_hop => OneHop, chain => Chain,
    default_hops => DefaultHops, two_hops => TwoHops, unlimited_hops => UnlimitedHops,
}

fn authed(ctx: &TestContext, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match ctx.admin_token.as_deref() {
        Some(token) => request.bearer_auth(token),
        None => request,
    }
}

fn gateway_url(ctx: &TestContext) -> String {
    std::env::var("EDGION_TEST_GATEWAY_ADMIN_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
        .map(|url| url.trim_end_matches('/').to_string())
        .unwrap_or_else(|| format!("http://{}:12001", ctx.target_host))
}

async fn get_data(ctx: &TestContext, url: &str, gateway: bool, missing_kind: Option<&str>) -> Result<Option<Value>> {
    let request = ctx.http_client.get(url).timeout(Duration::from_secs(3));
    let request = if gateway {
        match std::env::var("EDGION_GATEWAY_ADMIN_TOKEN").ok() {
            Some(token) => request.bearer_auth(token),
            None => authed(ctx, request),
        }
    } else {
        authed(ctx, request)
    };
    let response = request.send().await.with_context(|| format!("GET {url}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let status = response.status();
    let body: Value = response.json().await?;
    // The Gateway resource API reports absence in a 200 error envelope. Match
    // its exact missing-kind response, never treat an arbitrary error as deletion.
    if gateway
        && status == reqwest::StatusCode::OK
        && body["success"] == false
        && missing_kind.is_some_and(|kind| body["error"] == format!("{kind} not found"))
    {
        return Ok(None);
    }
    ensure!(
        status.is_success() && body["success"] == true,
        "GET {url}: {status} {body}"
    );
    Ok(body.get("data").filter(|value| !value.is_null()).cloned())
}

async fn resource(ctx: &TestContext, kind: &str, name: &str, gateway: bool) -> Result<Option<Value>> {
    let (base, prefix) = if gateway {
        (gateway_url(ctx), "configclient")
    } else {
        (ctx.admin_api_url(), "configserver")
    };
    get_data(
        ctx,
        &format!("{base}/{prefix}/{kind}?namespace={NS}&name={name}"),
        gateway,
        gateway.then_some(kind),
    )
    .await
}

fn condition(resource: &Value, type_: &str, expected: bool) -> Result<()> {
    let conditions = resource
        .pointer("/spec/currentStatus/conditions")
        .or_else(|| resource.pointer("/status/conditions"))
        .and_then(Value::as_array)
        .context("missing status.conditions")?;
    let condition = conditions
        .iter()
        .find(|c| c["type"] == type_)
        .with_context(|| format!("missing {type_} condition"))?;
    let status = if expected { "True" } else { "False" };
    ensure!(
        condition["status"] == status,
        "expected {type_}={status}, got {condition}"
    );
    if let Some(generation) = resource.pointer("/metadata/generation").and_then(Value::as_i64) {
        ensure!(
            condition["observedGeneration"] == generation,
            "stale {type_} generation"
        );
    }
    Ok(())
}

fn assert_overlay(actual: &Value, expected: &Value) -> Result<()> {
    for pointer in [
        "/spec/enable",
        "/spec/data/type",
        "/spec/data/config/regions",
        "/spec/data/config/clusterName",
        "/spec/data/config/regionName",
    ] {
        ensure!(
            actual.pointer(pointer) == expected.pointer(pointer),
            "published {pointer} differs: {actual}"
        );
    }
    Ok(())
}

async fn check_phase(ctx: &TestContext, phase: Phase) -> Result<()> {
    let mut expected = phase.resource();
    if phase == Phase::Unsupported {
        expected.as_mut().context("unsupported overlay absent")?["spec"]["data"] =
            json!({"type": "Unsupported", "config": {}});
    }
    let controller = resource(ctx, "EdgionConfigData", OVERLAY, false).await?;
    let gateway = resource(ctx, "EdgionConfigData", OVERLAY, true).await?;
    match &expected {
        Some(expected) => {
            let controller = controller.as_ref().context("Controller overlay absent")?;
            assert_overlay(controller, expected).context("Controller overlay")?;
            condition(controller, "Accepted", !phase.standalone_invalid())?;
            if phase == Phase::Unsupported {
                let accepted = controller
                    .pointer("/spec/currentStatus/conditions")
                    .or_else(|| controller.pointer("/status/conditions"))
                    .and_then(Value::as_array)
                    .context("missing status.conditions")?
                    .iter()
                    .find(|condition| condition["type"] == "Accepted")
                    .context("missing Accepted condition")?;
                ensure!(
                    accepted["reason"] == "Invalid",
                    "unsupported overlay must report Invalid"
                );
                for resource in [controller, gateway.as_ref().context("Gateway overlay absent")?] {
                    ensure!(
                        resource["spec"]["data"]["config"] == json!({}),
                        "unknown payload survived publication"
                    );
                }
            }
            assert_overlay(gateway.as_ref().context("Gateway overlay absent")?, expected)
                .context("Gateway publication")?;
        }
        None => ensure!(
            controller.is_none() && gateway.is_none(),
            "overlay deletion not published"
        ),
    }

    let effective = get_data(
        ctx,
        &format!("{}/api/v1/region-routes/effective", ctx.admin_api_url()),
        false,
        None,
    )
    .await?
    .context("effective API has no data")?;
    let entries = effective.as_array().context("effective data is not an array")?;
    if phase == Phase::Absent {
        for name in ["rrv-small", "rrv-large", "rrv-bad"] {
            for gateway in [false, true] {
                ensure!(
                    resource(ctx, "EdgionPlugins", name, gateway).await?.is_none(),
                    "plugin {name} remains"
                );
            }
            ensure!(
                !entries.iter().any(|e| e["namespace"] == NS && e["pluginName"] == name),
                "effective entry {name} remains"
            );
        }
        for name in CONSUMERS {
            for gateway in [false, true] {
                ensure!(
                    resource(ctx, "HTTPRoute", name, gateway).await?.is_none(),
                    "route {name} remains"
                );
            }
        }
        return Ok(());
    }

    let invalid = resource(ctx, "EdgionPlugins", "rrv-bad", false)
        .await?
        .context("invalid consumer sample missing")?;
    condition(&invalid, "Accepted", false)?;
    ensure!(
        entries
            .iter()
            .any(|e| e["pluginName"] == "rrv-bad" && e["configurationAvailable"] == false),
        "invalid consumer must remain observable"
    );
    for (index, name) in CONSUMERS.iter().enumerate() {
        let small = index == 0;
        let plugin = resource(ctx, "EdgionPlugins", name, false)
            .await?
            .context("consumer missing")?;
        condition(&plugin, "Accepted", true)?;
        condition(&plugin, "ResolvedRefs", phase.refs_resolved(small))?;
        let matches: Vec<_> = entries
            .iter()
            .filter(|e| e["namespace"] == NS && e["pluginName"] == *name)
            .collect();
        ensure!(matches.len() == 1, "expected one effective entry for {name}");
        let entry = matches[0];
        ensure!(
            entry["configurationAvailable"] == phase.applies(small),
            "wrong configurationAvailable for {name}"
        );
        let expected_regions = if phase.applies(small) {
            expected.as_ref().context("applied overlay absent")?["spec"]["data"]["config"]["regions"].clone()
        } else {
            Value::Null
        };
        ensure!(
            entry["regions"] == expected_regions,
            "wrong effective table for {name}: {entry}"
        );
        let (limit, probes): (u8, &[Probe]) = match (phase, small) {
            (Phase::DefaultHops, true) => (1, &[Probe::Reject(1), Probe::Local(1)]),
            (Phase::TwoHops, true) => (2, &[Probe::Forward(1), Probe::Reject(2)]),
            (Phase::UnlimitedHops, true) => (0, &[Probe::Forward(2)]),
            (Phase::DefaultHops | Phase::TwoHops | Phase::UnlimitedHops, false) => (1, &[Probe::Reject(1)]),
            _ => {
                check_traffic(ctx, name, phase, small, Probe::Original).await?;
                continue;
            }
        };
        let published = resource(ctx, "EdgionPlugins", name, true)
            .await?
            .context("Gateway consumer missing")?;
        let expected = (limit != 1).then(|| json!(limit));
        for consumer in [&plugin, &published] {
            let config = &consumer["spec"]["requestPlugins"][0]["config"];
            ensure!(
                config.is_object() && config.get("maxHops") == expected.as_ref(),
                "{name}: expected effective maxHops={limit} with the default omitted"
            );
        }
        for &probe in probes {
            check_traffic(ctx, name, phase, small, probe)
                .await
                .with_context(|| format!("{name} {probe:?}"))?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Probe {
    Original,
    Local(u8),
    Forward(u8),
    Reject(u8),
}

fn echoed_hop(body: &str) -> Result<Option<&str>> {
    let (_, headers) = body.split_once("\nHeaders:\n").context("missing echo headers")?;
    let mut values = headers.lines().filter_map(|line| {
        let (name, value) = line.trim().split_once(':')?;
        name.eq_ignore_ascii_case(HOP_HEADER).then_some(value.trim())
    });
    let value = values.next();
    ensure!(values.next().is_none(), "duplicate forwarded hop marker");
    Ok(value)
}

async fn check_traffic(ctx: &TestContext, name: &str, phase: Phase, small: bool, probe: Probe) -> Result<()> {
    let target = phase.selected(small);
    let trace = format!("rrv-{}", uuid::Uuid::new_v4());
    let mut request = ctx
        .http_client
        .get(format!("{}/echo", ctx.http_url()))
        .header("host", format!("{name}.example.com"))
        .header("X-Region-Hash", "10")
        .header("traceparent", crate::access_log_client::traceparent_for_marker(&trace))
        .header("access_log", "test_store")
        .timeout(Duration::from_secs(3));
    if let Probe::Local(hops) | Probe::Forward(hops) | Probe::Reject(hops) = probe {
        request = request.header(HOP_HEADER, hops.to_string());
    }
    if matches!(probe, Probe::Local(_)) {
        request = request.header("X-Direct-Region", "c");
    } else if matches!(phase, Phase::OneHop | Phase::Chain) {
        request = request.header("X-Direct-Region", "a");
    }
    let response = request.send().await?;
    let status = response.status().as_u16();
    if matches!(probe, Probe::Reject(_)) {
        ensure!(status == 508, "expected hop rejection, got {status}");
        let _ = response.bytes().await?;
    } else if target == "base" || matches!(probe, Probe::Local(_)) {
        ensure!(status == 200, "{name}: base pass-through returned {status}");
        let body = response.text().await?;
        ensure!(echoed_hop(&body)?.is_none(), "hop marker reached a local backend");
        ensure!(
            body.contains("Server: 0.0.0.0:30001"),
            "base response did not reach the shared backend"
        );
    } else if k8s_mode() {
        ensure!(status == 200, "{name}: selected cluster Service returned {status}");
        let port = if target == "a" { 30001 } else { 30002 };
        let body = response.text().await?;
        let next_hop = match probe {
            Probe::Forward(hops) => hops + 1,
            _ => 1,
        };
        ensure!(
            echoed_hop(&body)? == Some(next_hop.to_string().as_str()),
            "expected forwarded hop {next_hop}"
        );
        ensure!(
            body.contains(&format!("Server: 0.0.0.0:{port}")),
            "selected cluster Service reached the wrong listener"
        );
    } else {
        // Preserve the production post-resolution loopback guard. The access log proves
        // the selected target; an error status alone cannot distinguish a stale overlay.
        ensure!(
            matches!(status, 500 | 502),
            "{name}: external loopback target returned {status}"
        );
        let _ = response.bytes().await?;
    }
    let entry = ctx
        .access_log_client()
        .get_access_log_with_retry(&trace, 5, 100)
        .await?;
    ensure!(entry.route_name() == Some(name), "traffic used a different route");
    let stages = entry.data["stage_logs"].as_array().context("missing stage logs")?;
    let logs: Vec<_> = stages
        .iter()
        .filter_map(|s| s["edgion_plugins"].as_array())
        .flatten()
        .filter(|group| group["name"] == name)
        .filter_map(|group| group["logs"].as_array())
        .flatten()
        .filter(|p| p["name"] == "RegionRoute")
        .collect();
    ensure!(logs.len() == 1, "expected one RegionRoute execution");
    let log = logs[0].to_string();
    if matches!(probe, Probe::Reject(_)) {
        ensure!(
            entry.status_code() == Some(508) && entry.has_diagnostic("error", "RegionRouteHopLimitExceeded"),
            "missing hop-limit rejection in access log"
        );
        ensure!(entry.upstream_count() == 0, "hop rejection attempted an upstream");
    } else if matches!(probe, Probe::Local(_)) {
        ensure!(log.contains("local_region, pass"), "expected local region selection");
    } else if target == "base" {
        ensure!(log.contains("setting_"), "configuration error was not recorded: {log}");
    } else {
        let port = if target == "a" { 30001 } else { 30002 };
        if k8s_mode() {
            ensure!(
                entry.status_code() == Some(200),
                "cluster Service selection did not succeed"
            );
        } else {
            ensure!(
                entry.has_diagnostic("error", "BackendLocalhostNotAllowed"),
                "remote selection did not preserve the loopback security rejection"
            );
        }
        ensure!(
            log.contains(&format!("→{target} {}:{port}", backend_ip())),
            "wrong final target: {log}"
        );
    }
    if matches!(phase, Phase::OneHop | Phase::Chain) {
        ensure!(
            log.contains("failover a→b") && !log.contains("failover b→c"),
            "failover must execute exactly one hop: {log}"
        );
    }
    Ok(())
}

async fn publish(ctx: &ScenarioCtx, phase: Phase, name: &str) -> Result<()> {
    if let Some(resource) = phase.resource() {
        ctx.test_ctx
            .apply_yaml(&yaml_serde::to_string(&resource)?)
            .await
            .map_err(anyhow::Error::msg)?;
    } else {
        delete_if_present(&ctx.test_ctx, "EdgionConfigData", OVERLAY).await?;
    }
    ctx.wait_phase(SCENARIO, name, TIMEOUT).await
}

async fn stored(ctx: &TestContext, kind: &str, name: &str) -> Result<Option<Value>> {
    // ConfCenter GET returns the resource directly; configserver/configclient use
    // the {success, data} envelope. Keep the persisted-content observation separate.
    let url = format!("{}/api/v1/namespaced/{kind}/{NS}/{name}", ctx.admin_api_url());
    let response = authed(ctx, ctx.http_client.get(&url).timeout(Duration::from_secs(3)))
        .send()
        .await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let status = response.status();
    let resource: Value = response.json().await?;
    ensure!(
        status.is_success() && resource["kind"] == kind,
        "GET {url}: {status} {resource}"
    );
    Ok(Some(resource))
}

async fn delete_if_present(ctx: &TestContext, kind: &str, name: &str) -> Result<()> {
    if stored(ctx, kind, name).await?.is_some() {
        ctx.delete_resource(kind, NS, name).await.map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

async fn cleanup(ctx: &ScenarioCtx) -> Result<()> {
    for name in CONSUMERS {
        delete_if_present(&ctx.test_ctx, "HTTPRoute", name).await?;
    }
    for name in ["rrv-small", "rrv-large", "rrv-bad"] {
        delete_if_present(&ctx.test_ctx, "EdgionPlugins", name).await?;
    }
    delete_if_present(&ctx.test_ctx, "EdgionConfigData", OVERLAY).await?;
    ctx.wait_phase(SCENARIO, "absent", TIMEOUT).await
}

async fn failover(ctx: &TestContext, from: &str, to: &str, expected_status: u16) -> Result<()> {
    let before = stored(ctx, "EdgionConfigData", OVERLAY)
        .await?
        .context("stored overlay missing")?;
    let response = authed(
        ctx,
        ctx.http_client
            .post(format!(
                "{}/api/v1/cluster-region-settings/{NS}/{OVERLAY}/failover/preview",
                ctx.admin_api_url()
            ))
            .timeout(Duration::from_secs(5))
            .json(&json!({"regionName": from, "failoverTo": to})),
    )
    .send()
    .await?;
    let status = response.status().as_u16();
    ensure!(
        status == expected_status,
        "failover {from}->{to}: expected {expected_status}, got {status}"
    );
    if expected_status == 422 {
        let after = stored(ctx, "EdgionConfigData", OVERLAY)
            .await?
            .context("overlay disappeared after 422")?;
        ensure!(before["spec"] == after["spec"], "422 mutated stored spec");
        ensure!(
            before.pointer("/metadata/generation") == after.pointer("/metadata/generation"),
            "422 changed the configuration generation"
        );
        // Kubernetes may concurrently update status and thus resourceVersion; its
        // unchanged spec/generation is the portable no-write observation.
        if std::env::var("EDGION_TEST_K8S_MODE").as_deref() != Ok("true") {
            ensure!(
                before.pointer("/metadata/resourceVersion") == after.pointer("/metadata/resourceVersion"),
                "422 advanced the stored resourceVersion"
            );
        }
    } else {
        let preview: Value = response.json().await?;
        ensure!(preview["success"] == true, "failover preview failed");
        let precondition = preview
            .pointer("/data/precondition")
            .context("preview omitted precondition")?;
        let response = authed(
            ctx,
            ctx.http_client
                .post(format!(
                    "{}/api/v1/cluster-region-settings/{NS}/{OVERLAY}/failover",
                    ctx.admin_api_url()
                ))
                .timeout(Duration::from_secs(5))
                .json(&json!({"regionName":from,"failoverTo":to,"precondition":precondition})),
        )
        .send()
        .await?;
        ensure!(
            response.status().as_u16() == 200,
            "failover apply failed: {}",
            response.status()
        );
        let body: Value = response.json().await?;
        ensure!(
            body["success"] == true && body["modified"] == true && body["persistence"] == "persisted",
            "failover did not report a persisted write"
        );
        ensure!(
            body["controllerObservation"] == "not-confirmed" && body["gatewayApplication"] == "not-confirmed",
            "source persistence must not claim Controller or Gateway application"
        );
    }
    Ok(())
}

async fn run_inner(ctx: &ScenarioCtx) -> Result<()> {
    // Keep consumers unchanged through all setting-only transitions.
    let initial = Phase::Initial.resource().context("initial overlay missing")?;
    ctx.test_ctx
        .apply_yaml(&yaml_serde::to_string(&initial)?)
        .await
        .map_err(anyhow::Error::msg)?;
    if k8s_mode() {
        let source = ctx.resolve("initial/consumers.yaml");
        let consumers = tokio::fs::read_to_string(&source).await?;
        let consumers = consumers.replace("127.0.0.1", &backend_ip());
        let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
        crate::dynamic::apply::apply_yaml_documents(&client, &source, &consumers).await?;
    } else {
        ctx.apply_dir("initial").await?;
    }
    ctx.wait_phase(SCENARIO, "initial", TIMEOUT).await?;
    let mut consumer_specs = Vec::new();
    for name in CONSUMERS {
        consumer_specs.push(
            stored(&ctx.test_ctx, "EdgionPlugins", name)
                .await?
                .context("consumer absent")?["spec"]
                .clone(),
        );
    }

    for (phase, name) in [
        (Phase::Overlap, "overlap"),
        (Phase::SmallModulo, "small_modulo"),
        (Phase::BothModulos, "both_modulos"),
        (Phase::MalformedEndpoint, "malformed_endpoint"),
        (Phase::SelfTarget, "self_target"),
        (Phase::MissingTarget, "missing_target"),
        (Phase::Cycle, "cycle"),
        (Phase::Empty, "empty"),
        (Phase::Missing, "missing"),
        (Phase::Disabled, "disabled"),
        (Phase::WrongType, "wrong_type"),
        (Phase::Unsupported, "unsupported"),
        (Phase::Omitted, "omitted"),
    ] {
        // A distinct previous target b detects accidental retention of a last-good setting.
        publish(ctx, Phase::Replacement, "replacement").await?;
        publish(ctx, phase, name).await?;
        if phase.standalone_invalid() && !matches!(phase, Phase::Empty | Phase::Unsupported) {
            // Also validate the complete table when clearing an already absent field.
            failover(&ctx.test_ctx, "c", "", 422).await?;
        }
        publish(ctx, Phase::Initial, "initial").await?;
    }

    failover(&ctx.test_ctx, "a", "a", 422).await?;
    failover(&ctx.test_ctx, "a", "missing", 422).await?;
    failover(&ctx.test_ctx, "a", "b", 200).await?;
    ctx.wait_phase(SCENARIO, "one_hop", TIMEOUT).await?;
    failover(&ctx.test_ctx, "b", "c", 200).await?;
    ctx.wait_phase(SCENARIO, "chain", TIMEOUT).await?;
    failover(&ctx.test_ctx, "c", "a", 422).await?;
    ctx.wait_phase(SCENARIO, "chain", TIMEOUT).await?;
    for (name, spec) in CONSUMERS.iter().zip(&consumer_specs) {
        let current = stored(&ctx.test_ctx, "EdgionPlugins", name)
            .await?
            .context("consumer disappeared")?;
        ensure!(
            &current["spec"] == spec,
            "consumer {name} changed during setting-only transitions"
        );
    }

    // Keep the same remote destination while changing only rrv-small's forwarding budget.
    publish(ctx, Phase::Initial, "default_hops").await?;
    let mut plugin = json!({
        "apiVersion": "edgion.io/v1", "kind": "EdgionPlugins",
        "metadata": {"name": CONSUMERS[0], "namespace": NS},
        "spec": {"requestPlugins": consumer_specs[0]["requestPlugins"]},
    });
    for (limit, phase) in [
        (Some(2), "two_hops"),
        (Some(0), "unlimited_hops"),
        (None, "default_hops"),
    ] {
        let config = plugin["spec"]["requestPlugins"][0]["config"]
            .as_object_mut()
            .context("missing RegionRoute config")?;
        if let Some(limit) = limit {
            config.insert("maxHops".into(), json!(limit));
        } else {
            config.remove("maxHops");
        }
        ctx.test_ctx
            .apply_yaml(&yaml_serde::to_string(&plugin)?)
            .await
            .map_err(anyhow::Error::msg)?;
        ctx.wait_phase(SCENARIO, phase, TIMEOUT).await?;
    }
    Ok(())
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        cleanup(&ctx).await.context("initial cleanup")?;
        let result = run_inner(&ctx).await;
        let cleanup_result = cleanup(&ctx).await;
        match (result, cleanup_result) {
            (Err(error), Err(cleanup)) => Err(error.context(format!("cleanup also failed: {cleanup:#}"))),
            (Err(error), _) => Err(error),
            (Ok(()), cleanup) => cleanup,
        }
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "RegionRouteValidation",
    conf_path: "EdgionPlugins/RegionRoute/DynamicTest",
    run,
    phases: PHASES,
};

#[cfg(test)]
mod tests {
    use super::condition;
    use serde::Deserialize;
    use yaml_serde::Value;

    #[test]
    fn status_checks_use_current_projection_and_reject_stale_generation() {
        let mut resource = serde_json::json!({
            "metadata": {"generation": 3},
            "spec": {"currentStatus": {"conditions": [
                {"type": "Accepted", "status": "False", "observedGeneration": 3}
            ]}},
            "status": {"conditions": [
                {"type": "Accepted", "status": "True", "observedGeneration": 3}
            ]}
        });
        assert!(condition(&resource, "Accepted", false).is_ok());
        assert!(condition(&resource, "Accepted", true).is_err());
        resource["spec"]["currentStatus"]["conditions"][0]["observedGeneration"] = serde_json::json!(2);
        assert!(condition(&resource, "Accepted", false).is_err());
        resource["spec"] = serde_json::json!({});
        assert!(condition(&resource, "Accepted", true).is_ok());
    }

    fn documents(content: &str) -> Vec<Value> {
        yaml_serde::Deserializer::from_str(content)
            .map(|document| Value::deserialize(document).unwrap())
            .collect()
    }

    fn assert_consumer_topology(content: &str, backend_name: &str, endpoint_host: &str) {
        let documents = documents(content);
        let routes = documents
            .iter()
            .filter(|document| document["kind"] == "HTTPRoute")
            .collect::<Vec<_>>();
        let plugins = documents
            .iter()
            .filter(|document| document["kind"] == "EdgionPlugins")
            .collect::<Vec<_>>();
        assert_eq!(routes.len(), 2);
        assert_eq!(plugins.len(), 3);
        for route in routes {
            assert_eq!(route["spec"]["rules"][0]["backendRefs"][0]["name"], backend_name);
            assert_eq!(route["spec"]["rules"][0]["backendRefs"][0]["port"], 30001);
        }
        let _ = endpoint_host;
        for plugin in plugins {
            assert_eq!(
                plugin["spec"]["requestPlugins"][0]["config"]["clusterRegionRef"]["name"],
                "rrv-overlay"
            );
            assert!(plugin["spec"]["requestPlugins"][0]["config"].get("regions").is_none());
            assert!(plugin["spec"]["requestPlugins"][0]["config"].get("maxHops").is_none());
        }
    }

    #[test]
    fn consumer_fixtures_keep_local_and_k8s_backend_topologies_distinct() {
        assert_consumer_topology(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/integration/conf/EdgionPlugins/RegionRoute/DynamicTest/initial/consumers.yaml"
            )),
            "test-http",
            "127.0.0.1",
        );
        assert_consumer_topology(
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/k8s/conf/EdgionPlugins/RegionRoute/DynamicTest/initial/consumers.yaml"
            )),
            "edgion-test-server",
            "__EDGION_TEST_REGION_BACKEND_IP__",
        );
    }
}
