//! Revoke one Gateway TLS input at a time on the already bound shared listeners.
//! No Gateway or referenced material changes during a revoke/recreate cycle.

use super::ai_backend_cleanup::{combine_outcomes, delete_applied_resources, run_with_cleanup};
use crate::dynamic::apply::{apply_yaml_documents, build_client};
use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::ScenarioCtx;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::port_config::{PortConfig, PortKind};
use crate::suites::edgion_tls::mtls_failclose::{TlsProbe, FRONTEND_SERVER, VALID_CLIENT};
use crate::suites::status::helpers::fetch_resource_status;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

const OWNER: &str = "edgion-test";
const MATERIAL: &str = "tls-grant-material";
const FRONT: &str = "frontend-validation-gateway";
const BACK: &str = "backend-tls-gw-cert";
const FRONT_FIXTURE: &str = "FrontendValidation/Gateway_edgion-test_frontend-validation-gateway.yaml";
const BACK_FIXTURE: &str = "TLS/BackendTLSGatewayCert/Gateway.yaml";
const HOST: &str = "fv-mtls.example.com";
const PER_PORT: u16 = 31336;
const WAIT: Duration = Duration::from_secs(25);

const SERVING: &str = "serving";
const CLIENT: &str = "client";
const DEFAULT_CA: &str = "default-ca";
const PORT_CA: &str = "port-ca";
const TARGETS: [(&str, &str); 4] = [
    ("Secret", SERVING),
    ("Secret", CLIENT),
    ("Secret", DEFAULT_CA),
    ("ConfigMap", PORT_CA),
];

async fn apply(ctx: &ScenarioCtx, resource: Value) -> Result<()> {
    let client = build_client(&ctx.controller_url)?;
    apply_yaml_documents(
        &client,
        Path::new("gateway-tls-grant.yaml"),
        &serde_saphyr::to_string(&resource)?,
    )
    .await
    .map_err(|_| anyhow::anyhow!("failed to apply {} {}", resource["kind"], resource["metadata"]["name"]))
}

async fn grant(ctx: &ScenarioCtx, kind: &str, name: &str) -> Result<()> {
    apply(
        ctx,
        json!({
            "apiVersion":"gateway.networking.k8s.io/v1", "kind":"ReferenceGrant",
            "metadata":{"namespace":MATERIAL, "name":name},
            "spec":{"from":[{"group":"gateway.networking.k8s.io","kind":"Gateway","namespace":OWNER}],
                "to":[{"group":"","kind":kind,"name":name}]}
        }),
    )
    .await
}

async fn install(ctx: &ScenarioCtx) -> Result<()> {
    for (name, crt, key) in [
        (SERVING, FRONTEND_SERVER, "edgion-tests/certs/mtls/fv-server.key"),
        (CLIENT, VALID_CLIENT.0, VALID_CLIENT.1),
    ] {
        let cert = STANDARD.encode(tokio::fs::read(crt).await?);
        let key = STANDARD.encode(tokio::fs::read(key).await?);
        apply(
            ctx,
            json!({
                "apiVersion":"v1","kind":"Secret","metadata":{"namespace":MATERIAL,"name":name},
                "type":"kubernetes.io/tls","data":{"tls.crt":cert,"tls.key":key}
            }),
        )
        .await?;
    }
    let ca = tokio::fs::read_to_string("edgion-tests/certs/mtls/client-ca.crt").await?;
    apply(
        ctx,
        json!({
            "apiVersion":"v1","kind":"Secret","metadata":{"namespace":MATERIAL,"name":DEFAULT_CA},
            "type":"Opaque","data":{"ca.crt":STANDARD.encode(&ca)}
        }),
    )
    .await?;
    apply(
        ctx,
        json!({
            "apiVersion":"v1","kind":"ConfigMap","metadata":{"namespace":MATERIAL,"name":PORT_CA},
            "data":{"ca.crt":ca}
        }),
    )
    .await?;
    for (kind, name) in TARGETS {
        grant(ctx, kind, name).await?;
    }

    // Keep the second listener's local serving certificate as an independent control.
    let mut front: Value =
        edgion_resources::yaml::from_str(&tokio::fs::read_to_string(ctx.resolve(FRONT_FIXTURE)).await?)?;
    let mut back: Value =
        edgion_resources::yaml::from_str(&tokio::fs::read_to_string(ctx.resolve(BACK_FIXTURE)).await?)?;
    front["spec"]["listeners"][0]["tls"]["certificateRefs"] = json!([{"name":SERVING,"namespace":MATERIAL}]);
    let validation = |kind: &str, name: &str| {
        json!({"caCertificateRefs":[
            {"group":"","kind":kind,"name":name,"namespace":MATERIAL}
        ]})
    };
    let frontend = &mut front["spec"]["tls"]["frontend"];
    frontend["default"]["validation"] = validation("Secret", DEFAULT_CA);
    frontend["perPort"][0]["tls"]["validation"] = validation("ConfigMap", PORT_CA);
    back["spec"]["tls"]["backend"]["clientCertificateRef"] = json!({"name":CLIENT,"namespace":MATERIAL});
    apply(ctx, front).await?;
    apply(ctx, back).await
}

fn resolved(conditions: &[Value], denied: bool) -> Result<()> {
    let mut matches = conditions.iter().filter(|c| c["type"] == "ResolvedRefs");
    let condition = matches.next().context("missing ResolvedRefs")?;
    ensure!(matches.next().is_none(), "duplicate ResolvedRefs");
    let (status, reason) = if denied {
        ("False", "RefNotPermitted")
    } else {
        ("True", "ResolvedRefs")
    };
    ensure!(
        condition["status"] == status && condition["reason"] == reason,
        "expected ResolvedRefs {status}/{reason}, got {}/{}",
        condition["status"],
        condition["reason"]
    );
    Ok(())
}

fn listener(gateway: &Value, name: &str, denied: bool) -> Result<()> {
    let mut matches = gateway["status"]["listeners"]
        .as_array()
        .context("missing listener status")?
        .iter()
        .filter(|entry| entry["name"] == name);
    let conditions = matches.next().context("missing listener")?["conditions"]
        .as_array()
        .context("missing listener conditions")?;
    ensure!(matches.next().is_none(), "ambiguous listener");
    resolved(conditions, denied)?;
    ensure!(
        conditions
            .iter()
            .any(|c| c["type"] == "Programmed" && c["status"] == if denied { "False" } else { "True" }),
        "unexpected Programmed status"
    );
    Ok(())
}

// A transport error or a stalled handshake is never evidence of revocation.
// Each pinned TLS 1.2 probe opens a fresh socket with resumption disabled.
async fn probe(ctx: &TestContext, port: u16, denied: bool, fallback: bool) -> Result<()> {
    let valid = TlsProbe::new(HOST, FRONTEND_SERVER, Some(VALID_CLIENT))
        .map_err(anyhow::Error::msg)?
        .run(&ctx.target_host, port)
        .await
        .map_err(anyhow::Error::msg)?;
    if denied {
        return valid.require_peer_close().map_err(anyhow::Error::msg);
    }
    valid.require_complete().map_err(anyhow::Error::msg)?;
    let anonymous = TlsProbe::new(HOST, FRONTEND_SERVER, None)
        .map_err(anyhow::Error::msg)?
        .run(&ctx.target_host, port)
        .await
        .map_err(anyhow::Error::msg)?;
    if fallback {
        anonymous.require_complete()
    } else {
        anonymous.require_authenticated_alert(rustls::AlertDescription::HandshakeFailure)
    }
    .map_err(anyhow::Error::msg)
}

async fn check(ctx: &TestContext, phase: &str) -> Result<()> {
    let front = fetch_resource_status(ctx, "Gateway", OWNER, FRONT)
        .await
        .map_err(anyhow::Error::msg)?;
    let back = fetch_resource_status(ctx, "Gateway", OWNER, BACK)
        .await
        .map_err(anyhow::Error::msg)?;
    let baseline = phase == "baseline";
    let default_denied = matches!(phase, SERVING | DEFAULT_CA);
    let port_denied = phase == PORT_CA;
    let client_denied = phase == CLIENT;
    // The borrowed fixtures are also healthy. Require the intended generation
    // before a successful control can stand for the cross-namespace setup.
    let frontend = &front["spec"]["tls"]["frontend"];
    for (reference, local, remote) in [
        (
            &front["spec"]["listeners"][0]["tls"]["certificateRefs"][0],
            "fv-server-cert",
            SERVING,
        ),
        (
            &frontend["default"]["validation"]["caCertificateRefs"][0],
            "fv-client-ca",
            DEFAULT_CA,
        ),
        (
            &frontend["perPort"][0]["tls"]["validation"]["caCertificateRefs"][0],
            "fv-client-ca",
            PORT_CA,
        ),
        (
            &back["spec"]["tls"]["backend"]["clientCertificateRef"],
            "gateway-client-cert",
            CLIENT,
        ),
    ] {
        let (namespace, name) = if baseline { (OWNER, local) } else { (MATERIAL, remote) };
        ensure!(
            reference["namespace"].as_str().unwrap_or(OWNER) == namespace && reference["name"] == name,
            "TLS reference {namespace}/{name} not yet applied"
        );
    }
    resolved(crate::dynamic::status::conditions(&front)?, false).context(FRONT)?;
    resolved(crate::dynamic::status::conditions(&back)?, client_denied).context(BACK)?;
    listener(&front, "https-fv", default_denied).context("default listener")?;
    listener(&front, "https-fv-insecure", port_denied).context("per-port listener")?;
    listener(&back, "http", false).context("backend listener")?;
    probe(ctx, ctx.https_port, default_denied, false)
        .await
        .context("default handshake")?;
    probe(ctx, PER_PORT, port_denied, baseline)
        .await
        .context("per-port handshake")?;

    let port = PortConfig::load()
        .map_err(anyhow::Error::msg)?
        .require_port("Gateway/TLS/BackendTLSGatewayCert", PortKind::Http)
        .map_err(anyhow::Error::msg)?;
    let origin = ctx.with_http_port(port).http_url();
    for (path, expected, marker) in [
        ("backend-gw-cert-plaintext", 200, "Server: 0.0.0.0:30001"),
        (
            "backend-gw-cert",
            if client_denied { 502 } else { 200 },
            "Server: 0.0.0.0:30052",
        ),
    ] {
        let response = ctx
            .http_client
            .get(format!("{origin}/{path}/health"))
            .header("Connection", "close")
            .timeout(Duration::from_secs(3))
            .send()
            .await?;
        ensure!(
            response.status() == expected,
            "{path} expected {expected}, got {}",
            response.status()
        );
        if expected == 200 {
            ensure!(
                response.text().await?.contains(marker),
                "{path} reached the wrong backend"
            );
        }
    }
    Ok(())
}

struct GrantSuite(&'static str);

impl TestSuite for GrantSuite {
    fn name(&self) -> &str {
        "Gateway TLS ReferenceGrant"
    }
    fn port_key(&self) -> Option<&str> {
        Some("Gateway/FrontendValidation")
    }
    fn port_kind(&self) -> PortKind {
        PortKind::Https
    }
    fn test_cases(&self) -> Vec<TestCase> {
        let phase = self.0;
        vec![TestCase::new(
            phase,
            "Check scoped status, fresh TLS handshakes and backend identity",
            move |ctx| {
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

async fn restore(ctx: &ScenarioCtx) -> Result<()> {
    let keys = TARGETS
        .into_iter()
        .flat_map(|(kind, name)| [("ReferenceGrant", MATERIAL, name), (kind, MATERIAL, name)])
        .collect::<Vec<_>>();
    combine_outcomes([
        ("frontend fixture", ctx.apply_dir(FRONT_FIXTURE).await),
        ("backend fixture", ctx.apply_dir(BACK_FIXTURE).await),
        ("material cleanup", delete_applied_resources(ctx, &keys).await),
        ("restored listeners", ctx.wait_phase(SCENARIO, "baseline", WAIT).await),
    ])
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        ensure!(
            std::env::var("EDGION_TEST_K8S_MODE").as_deref() != Ok("true"),
            "GatewayTlsReferenceGrant requires the shared local certificate fixtures"
        );
        run_with_cleanup(
            restore(&ctx),
            async {
                install(&ctx).await?;
                ctx.wait_phase(SCENARIO, "allowed", WAIT).await?;
                for (kind, name) in TARGETS {
                    delete_applied_resources(&ctx, &[("ReferenceGrant", MATERIAL, name)]).await?;
                    ctx.wait_phase(SCENARIO, name, WAIT).await?;
                    grant(&ctx, kind, name).await?;
                    ctx.wait_phase(SCENARIO, "allowed", WAIT).await?;
                }
                Ok(())
            },
            |_| restore(&ctx),
        )
        .await
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "GatewayTlsReferenceGrant",
    conf_path: "Gateway",
    run,
    phases: &[
        PhaseSuite {
            name: "baseline",
            factory: || Box::new(GrantSuite("baseline")),
        },
        PhaseSuite {
            name: "allowed",
            factory: || Box::new(GrantSuite("allowed")),
        },
        PhaseSuite {
            name: SERVING,
            factory: || Box::new(GrantSuite(SERVING)),
        },
        PhaseSuite {
            name: CLIENT,
            factory: || Box::new(GrantSuite(CLIENT)),
        },
        PhaseSuite {
            name: DEFAULT_CA,
            factory: || Box::new(GrantSuite(DEFAULT_CA)),
        },
        PhaseSuite {
            name: PORT_CA,
            factory: || Box::new(GrantSuite(PORT_CA)),
        },
    ],
};
