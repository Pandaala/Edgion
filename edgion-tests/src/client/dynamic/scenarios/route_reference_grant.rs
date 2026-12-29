//! Native Service references on the shared HTTP listener. Only the Grant changes
//! after the group-defaulting test, so neither affected Route can refresh itself.

use super::ai_backend_cleanup::{cleanup_resources, combine_outcomes, run_with_cleanup};
use crate::access_log_client::{trace_id_for_marker, traceparent_for_marker};
use crate::dynamic::scenario::ScenarioRunFuture;
use crate::dynamic::{status, PhaseSuite, Scenario, ScenarioCtx};
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::suites::status::helpers::fetch_resource_status;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const TARGET_NS: &str = "edgion-backend";
const GRANT: &str = "route-grant-dynamic";
const SERVICE_A: &str = "route-grant-a";
const SERVICE_B: &str = "route-grant-b";
const PORT: u16 = 30002;
const TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Copy)]
struct Route {
    namespace: &'static str,
    name: &'static str,
    service: &'static str,
}

impl Route {
    fn host(self) -> String {
        format!("{}.example.com", self.name)
    }
}

// Each transition changes one authorization dimension while the other stays fixed.
const FIRST: Route = Route {
    namespace: "edgion-default",
    name: "route-grant-first",
    service: SERVICE_A,
};
const NEW_SOURCE: Route = Route {
    namespace: "edgion-test",
    name: "route-grant-source",
    service: SERVICE_A,
};
const NEW_TARGET: Route = Route {
    namespace: "edgion-test",
    name: "route-grant-target",
    service: SERVICE_B,
};
const ROUTES: [Route; 3] = [FIRST, NEW_SOURCE, NEW_TARGET];

fn kubernetes() -> bool {
    std::env::var("EDGION_TEST_K8S_MODE").as_deref() == Ok("true")
}

fn parent() -> Value {
    json!({"name":"edgion-plugins-gateway","namespace":"edgion-test","sectionName":"http"})
}

async fn apply(ctx: &TestContext, resource: Value) -> Result<()> {
    ctx.apply_yaml(&serde_saphyr::to_string(&resource)?)
        .await
        .map_err(anyhow::Error::msg)
}

async fn setup_services(ctx: &TestContext) -> Result<()> {
    // Kubernetes owns both selector Services via the runner's initial fixtures
    // and generates their EndpointSlices against one shared receipt recorder.
    if kubernetes() {
        return Ok(());
    }
    for name in [SERVICE_A, SERVICE_B] {
        apply(
            ctx,
            json!({
                "apiVersion":"v1", "kind":"Service",
                "metadata":{"namespace":TARGET_NS,"name":name},
                "spec":{"ports":[{"name":"http","port":PORT,"targetPort":PORT}]}
            }),
        )
        .await?;
        apply(
            ctx,
            json!({
                "apiVersion":"discovery.k8s.io/v1", "kind":"EndpointSlice",
                "metadata":{"namespace":TARGET_NS,"name":name,"labels":{"kubernetes.io/service-name":name}},
                "addressType":"IPv4","ports":[{"name":"http","port":PORT,"protocol":"TCP"}],
                "endpoints":[{"addresses":["127.0.0.1"],"conditions":{"ready":true}}]
            }),
        )
        .await?;
    }
    Ok(())
}

async fn apply_route(ctx: &TestContext, route: Route, literal_core: bool) -> Result<()> {
    let mut backend = json!({"namespace":TARGET_NS,"name":route.service,"port":PORT});
    if literal_core {
        backend["group"] = json!("core");
    }
    apply(
        ctx,
        json!({
            "apiVersion":"gateway.networking.k8s.io/v1","kind":"HTTPRoute",
            "metadata":{"namespace":route.namespace,"name":route.name},
            "spec":{"parentRefs":[parent()],"hostnames":[route.host()],"rules":[{"backendRefs":[backend]}]}
        }),
    )
    .await
}

async fn grant(ctx: &TestContext, route: Route) -> Result<()> {
    apply(
        ctx,
        json!({
            "apiVersion":"gateway.networking.k8s.io/v1","kind":"ReferenceGrant",
            "metadata":{"namespace":TARGET_NS,"name":GRANT},
            "spec":{
                "from":[{"group":"gateway.networking.k8s.io","kind":"HTTPRoute","namespace":route.namespace}],
                "to":[{"group":"","kind":"Service","name":route.service}]
            }
        }),
    )
    .await
}

#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Absent,
    Allowed,
    Invalid,
    Denied,
}
use Outcome::*;

#[derive(Clone, Copy)]
struct Phase(&'static str, [Outcome; 3]);

const ABSENT: Phase = Phase("absent", [Absent; 3]);
const ALLOWED: Phase = Phase("allowed", [Allowed, Denied, Denied]);
const INVALID: Phase = Phase("invalid", [Invalid, Denied, Denied]);
const REVOKED: Phase = Phase("revoked", [Denied; 3]);
const SWITCHED_SOURCE: Phase = Phase("switched-source", [Denied, Allowed, Denied]);
const SWITCHED_TARGET: Phase = Phase("switched-target", [Denied, Denied, Allowed]);

async fn ready(ctx: &TestContext, route: Route, expected: Outcome) -> Result<()> {
    if expected != Absent {
        let resource = fetch_resource_status(ctx, "HTTPRoute", route.namespace, route.name)
            .await
            .map_err(anyhow::Error::msg)?;
        let gateway = serde_json::from_value(parent())?;
        let (resolved, reason) = match expected {
            Invalid => ("False", Some("InvalidKind")),
            Denied => ("False", Some("RefNotPermitted")),
            _ => ("True", None),
        };
        ensure!(
            status::has_condition(&resource, "HTTPRoute", &gateway, "Accepted", "True", None)?
                && status::has_condition(&resource, "HTTPRoute", &gateway, "ResolvedRefs", resolved, reason)?,
            "waiting for Accepted=True and ResolvedRefs={resolved} {reason:?}"
        );
    }
    // A status update alone does not establish Gateway publication.
    let response = ctx
        .http_client
        .get(format!("{}/health", ctx.http_url()))
        .header("host", route.host())
        .timeout(Duration::from_secs(3))
        .send()
        .await?;
    let code = match expected {
        Absent => 404,
        Allowed => 200,
        Denied | Invalid => 500,
    };
    ensure!(
        response.status() == code,
        "expected HTTP {code}, got {}",
        response.status()
    );
    Ok(())
}

impl TestSuite for Phase {
    fn name(&self) -> &str {
        "Native Service reference publication"
    }

    fn port_key(&self) -> Option<&str> {
        Some("EdgionPlugins")
    }

    fn test_cases(&self) -> Vec<TestCase> {
        ROUTES
            .into_iter()
            .zip(self.1)
            .map(|(route, expected)| {
                TestCase::new(route.name, "Check parent conditions and HTTP outcome", move |ctx| {
                    Box::pin(async move {
                        let start = Instant::now();
                        match ready(&ctx, route, expected).await {
                            Ok(()) => TestResult::passed(start.elapsed()),
                            Err(error) => TestResult::failed(start.elapsed(), format!("{error:#}")),
                        }
                    })
                })
            })
            .collect()
    }
}

// A fresh request after the publication barrier must pass on its first attempt.
// The primary recorder writes synchronously before responding. Check both its
// trace-specific receipt and the Gateway's terminal decision, including denials.
async fn probe(ctx: &TestContext, route: Route, expected: Outcome) -> Result<()> {
    let marker = uuid::Uuid::new_v4().to_string();
    let response = ctx
        .http_client
        .post(format!("{}/mirror/capture", ctx.http_url()))
        .header("host", route.host())
        .header("traceparent", traceparent_for_marker(&marker))
        .header("access_log", "test_store")
        .timeout(Duration::from_secs(3))
        .send()
        .await?;
    let code = if expected == Allowed { 200 } else { 500 };
    ensure!(
        response.status() == code,
        "expected HTTP {code}, got {}",
        response.status()
    );
    let _ = response.bytes().await?;
    let log = ctx
        .access_log_client()
        .get_access_log_with_retry(&marker, 30, 100)
        .await?;
    ensure!(
        log.route_name() == Some(route.name) && log.route_namespace() == Some(route.namespace),
        "wrong Route"
    );
    if expected == Allowed {
        ensure!(
            log.backend_name() == Some(route.service) && log.backend_namespace() == Some(TARGET_NS),
            "wrong Service"
        );
    } else {
        let diagnostic = if expected == Invalid {
            "BackendUnsupportedKind"
        } else {
            "RefDenied"
        };
        ensure!(
            log.has_diagnostic("error", diagnostic) && log.upstream_count() == 0,
            "expected {diagnostic} with no upstream attempt"
        );
    }

    let mut recorder = reqwest::Url::parse(&ctx.http_url())?;
    if kubernetes() {
        recorder.set_host(Some(&format!("{}.{TARGET_NS}.svc.cluster.local", route.service)))?;
    }
    recorder
        .set_port(Some(PORT))
        .map_err(|_| anyhow::anyhow!("invalid recorder port"))?;
    recorder.set_path(&format!("/mirror/query/{}", trace_id_for_marker(&marker)));
    let result: Value = ctx
        .http_client
        .get(recorder)
        .timeout(Duration::from_secs(3))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let captures = result["captures"].as_array().context("missing recorder captures")?;
    ensure!(
        captures.len() == usize::from(expected == Allowed),
        "unexpected backend receipt count {}",
        captures.len()
    );
    Ok(())
}

async fn verify(ctx: &ScenarioCtx, phase: Phase) -> Result<()> {
    ctx.wait_phase(SCENARIO, phase.0, TIMEOUT).await?;
    for (route, expected) in ROUTES.into_iter().zip(phase.1) {
        probe(&ctx.test_ctx, route, expected)
            .await
            .with_context(|| format!("{}: {}", phase.0, route.name))?;
    }
    Ok(())
}

async fn reset(ctx: &ScenarioCtx) -> Result<()> {
    let mut keys = ROUTES.map(|r| ("HTTPRoute", r.namespace, r.name)).to_vec();
    keys.push(("ReferenceGrant", TARGET_NS, GRANT));
    if !kubernetes() {
        for name in [SERVICE_A, SERVICE_B] {
            keys.extend([("EndpointSlice", TARGET_NS, name), ("Service", TARGET_NS, name)]);
        }
    }
    combine_outcomes([
        ("delete", cleanup_resources(ctx, &keys).await),
        ("absence", ctx.wait_phase(SCENARIO, ABSENT.0, TIMEOUT).await),
    ])
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        let test = &ctx.test_ctx;
        run_with_cleanup(
            reset(&ctx),
            async {
                setup_services(test).await?;
                grant(test, FIRST).await?;
                for route in ROUTES {
                    apply_route(test, route, false).await?;
                }
                verify(&ctx, ALLOWED).await?;
                apply_route(test, FIRST, true).await?;
                verify(&ctx, INVALID).await?;
                apply_route(test, FIRST, false).await?;
                verify(&ctx, ALLOWED).await?;
                test.delete_resource("ReferenceGrant", TARGET_NS, GRANT)
                    .await
                    .map_err(anyhow::Error::msg)?;
                verify(&ctx, REVOKED).await?;
                grant(test, FIRST).await?;
                verify(&ctx, ALLOWED).await?;
                grant(test, NEW_SOURCE).await?;
                verify(&ctx, SWITCHED_SOURCE).await?;
                grant(test, NEW_TARGET).await?;
                verify(&ctx, SWITCHED_TARGET).await
            },
            |_| reset(&ctx),
        )
        .await
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "RouteReferenceGrant",
    conf_path: "HTTPRoute/Backend/ReferenceGrant/DynamicTest",
    run,
    phases: &[
        PhaseSuite {
            name: ABSENT.0,
            factory: || Box::new(ABSENT),
        },
        PhaseSuite {
            name: ALLOWED.0,
            factory: || Box::new(ALLOWED),
        },
        PhaseSuite {
            name: INVALID.0,
            factory: || Box::new(INVALID),
        },
        PhaseSuite {
            name: REVOKED.0,
            factory: || Box::new(REVOKED),
        },
        PhaseSuite {
            name: SWITCHED_SOURCE.0,
            factory: || Box::new(SWITCHED_SOURCE),
        },
        PhaseSuite {
            name: SWITCHED_TARGET.0,
            factory: || Box::new(SWITCHED_TARGET),
        },
    ],
};
