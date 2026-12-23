//! Shared-topology policy phase assertions, including real upstream controls.

use anyhow::{ensure, Context, Result};
use std::io::ErrorKind;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::metrics_helper::counter_value;
use crate::suites::status::helpers::{controller_local_status, fetch_resource_status, parent_entry_has};
use crate::suites::tls_route::probe_tls_policy;

pub const MOCK_BODY: &str = "PP-MOCK-TERMINATED";
const BLOCK_BODY: &str = r#"{"message":"plugin disabled by policy"}"#;
const FOREIGN_TARGETS: &[(&str, &str)] = &[("edgionplugins", "pp-response"), ("edgionstreamplugins", "pp-stream")];

#[derive(Clone, Copy)]
pub enum Outcome {
    Allowed,
    LocalAttachment,
    ForeignAttachment,
    Block(u16),
    Bypass,
    MissingConfig,
    Retargeted,
}

#[derive(Clone, Copy)]
pub struct PolicySuite {
    pub a: Outcome,
    pub b: Outcome,
    pub invalid_sources: bool,
}

fn counter(raw: &str, bypass: bool) -> f64 {
    counter_value(
        raw,
        if bypass {
            "edgion_gateway_plugin_policy_bypassed_total"
        } else {
            "edgion_gateway_plugin_policy_blocked_total"
        },
        &[("plugin", "http/Mock")],
    )
}

pub(crate) fn policy_http_url(host: &str, port: u16, path: &str) -> String {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => format!("http://{}{path}", std::net::SocketAddr::new(ip, port)),
        Err(_) => format!("http://{host}:{port}{path}"),
    }
}

async fn http_probe(ctx: &TestContext, label: &str, port: u16, path: &str, outcome: Outcome) -> Result<()> {
    let trace = uuid::Uuid::new_v4().simple().to_string();
    let metric_before = match outcome {
        Outcome::Block(_) | Outcome::Bypass if path == "mock" => Some(counter(
            &ctx.metrics_client().fetch_raw_metrics().await?,
            matches!(outcome, Outcome::Bypass),
        )),
        _ => None,
    };
    let response = ctx
        .http_client
        .get(policy_http_url(&ctx.target_host, port, &format!("/{path}")))
        .header("host", format!("pp-{label}.example.com"))
        .header("x-trace-id", &trace)
        .header("access_log", "test_store")
        .header("traceparent", format!("00-{trace}-0123456789abcdef-01"))
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    let response = response?;
    let status = response.status().as_u16();
    // The /body route has no response header modifier of its own.
    if matches!(outcome, Outcome::LocalAttachment) {
        ensure!(
            status == 200
                && response
                    .headers()
                    .get("x-policy-response")
                    .is_some_and(|v| v == "active"),
            "local Gateway plugin did not apply to {label}/{path} (status {status})"
        );
    }
    if path == "response" {
        ensure!(
            response.headers().contains_key("x-policy-response") == matches!(outcome, Outcome::Allowed),
            "response-stage plugin effect disagrees with scope policy"
        );
    }
    let body = response.text().await?;
    match outcome {
        Outcome::ForeignAttachment => {
            ensure!(
                status == 500,
                "{label}/{path}: foreign plugin reference returned {status}"
            );
            let logs = ctx.access_log_client();
            let entry = logs.get_access_log_with_retry(&trace, 20, 100).await?;
            logs.delete_access_log(&trace).await?;
            ensure!(
                entry.status_code() == Some(500)
                    && entry.upstream_count() == 0
                    && serde_json::to_string(&entry.data)?.contains("MissingEdgionPlugins"),
                "foreign plugin reference was not rejected at the plugin gate"
            );
        }
        Outcome::Block(expected) => {
            ensure!(status == expected, "{label}/{path}: expected {expected}, got {status}");
            ensure!(body == BLOCK_BODY, "policy block must have only its generic body");
        }
        Outcome::Allowed if path == "async" => {
            ensure!(
                status == 500,
                "wrong-stage declaration must fail closed before policy restriction"
            );
        }
        Outcome::Allowed if matches!(path, "mock" | "dsl" | "waf") => {
            ensure!(
                status == 200 && body == MOCK_BODY,
                "{label}/{path}: allowed or retained Mock did not execute ({status})"
            );
        }
        Outcome::Allowed | Outcome::Bypass | Outcome::LocalAttachment => {
            ensure!(status == 200, "{label}/{path}: expected upstream success, got {status}");
            ensure!(
                body.starts_with("Server: 0.0.0.0:30001\n"),
                "{label}/{path}: real upstream was not reached"
            );
            ensure!(!body.contains(MOCK_BODY), "bypassed Mock still executed");
        }
        Outcome::MissingConfig | Outcome::Retargeted => anyhow::bail!("expected a withdrawn listener"),
    }
    if let Some(before) = metric_before {
        let bypass = matches!(outcome, Outcome::Bypass);
        let entry = ctx
            .access_log_client()
            .get_access_log_with_retry(&trace, 20, 100)
            .await?;
        let encoded = serde_json::to_string(&entry.data)?;
        let action = if bypass {
            "PluginPolicyBypass"
        } else {
            "PluginPolicyBlock"
        };
        ensure!(
            encoded.contains(action) && encoded.contains("http/Mock"),
            "missing policy PluginLog ownership"
        );
        ensure!(
            entry.status_code() == Some(status.into()),
            "access log status differs from response"
        );
        if !bypass {
            ensure!(entry.upstream_count() == 0, "blocked request reached upstream");
        }
        let after = counter(&ctx.metrics_client().fetch_raw_metrics().await?, bypass);
        ensure!(after > before, "policy decision did not increment its existing counter");
        ctx.access_log_client().delete_access_log(&trace).await?;
    }
    Ok(())
}

fn policy_close(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe
    )
}

// Withdrawal happens at connection admission, before HTTP parsing. Require
// a successful connect and a close with zero response bytes, never a timeout.
pub(crate) async fn withdrawn_http(ctx: &TestContext, outcome: Outcome) -> Result<()> {
    let visible = match outcome {
        Outcome::MissingConfig => {
            !gateway_objects(ctx, "edgiongatewayconfig")
                .await?
                .iter()
                .any(|c| c["metadata"]["name"] == "pp-a")
                && gateway_objects(ctx, "gateway").await?.iter().any(|g| {
                    g["metadata"]["name"] == "pp-a"
                        && g["metadata"]["namespace"] == "edgion-test"
                        && g["spec"]["sharedListenerAdmissionPending"] == true
                })
        }
        Outcome::Retargeted => gateway_objects(ctx, "gatewayclass")
            .await?
            .iter()
            .any(|class| class["metadata"]["name"] == "pp-a" && class["spec"]["parametersRef"]["name"] == "pp-b"),
        _ => anyhow::bail!("expected a withdrawal phase"),
    };
    ensure!(visible, "waiting for pp-a configuration change");
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut stream = TcpStream::connect((ctx.target_host.as_str(), 58330)).await?;
        let request = b"GET /mock HTTP/1.1\r\nHost: pp-a.example.com\r\nConnection: close\r\n\r\n";
        if let Err(error) = stream.write_all(request).await {
            ensure!(policy_close(&error), "unexpected write failure: {error}");
            return Ok(());
        }
        match stream.read(&mut [0]).await {
            Ok(0) => Ok(()),
            Err(error) if policy_close(&error) => Ok(()),
            Err(error) => Err(error.into()),
            Ok(_) => anyhow::bail!("withdrawn pp-a listener returned HTTP bytes"),
        }
    })
    .await
    .context("withdrawn pp-a listener did not close")?
}

async fn tcp_probe(ctx: &TestContext, port: u16) -> Result<bool> {
    // Refusal/timeouts are environment failures, never evidence of a policy deny.
    let mut stream = tokio::time::timeout(
        Duration::from_secs(3),
        TcpStream::connect((ctx.target_host.as_str(), port)),
    )
    .await
    .context("TCP connect timed out")??;
    let payload = b"policy-echo";
    if let Err(error) = stream.write_all(payload).await {
        if policy_close(&error) {
            return Ok(false);
        }
        return Err(error.into());
    }
    let mut received = [0; 11];
    match tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut received)).await {
        Ok(Ok(_)) => {
            ensure!(&received == payload, "TCP echo mismatch");
            Ok(true)
        }
        Ok(Err(error)) if policy_close(&error) => Ok(false),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => anyhow::bail!("TCP response timed out"),
    }
}

pub async fn udp_socket(ctx: &TestContext, port: u16) -> Result<UdpSocket> {
    let target = tokio::net::lookup_host((ctx.target_host.as_str(), port))
        .await?
        .next()
        .context("UDP target resolved to no addresses")?;
    let socket = UdpSocket::bind(if target.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await?;
    socket.connect(target).await?;
    Ok(socket)
}

pub async fn udp_echo(socket: &UdpSocket, allowed: bool) -> Result<()> {
    let payload = uuid::Uuid::new_v4().to_string();
    socket.send(payload.as_bytes()).await?;
    let mut received = [0; 128];
    match tokio::time::timeout(Duration::from_millis(750), socket.recv(&mut received)).await {
        Ok(Ok(length)) => {
            ensure!(allowed, "denied new UDP session reached upstream");
            ensure!(&received[..length] == payload.as_bytes(), "UDP echo mismatch");
            Ok(())
        }
        Ok(Err(error)) => Err(error.into()),
        Err(_) => {
            ensure!(!allowed, "allowed UDP session did not echo");
            Ok(())
        }
    }
}

async fn stream_route_status(ctx: &TestContext, foreign: bool) -> Result<()> {
    let (status, reason) = if foreign {
        ("False", "InvalidStreamPluginsRef")
    } else {
        ("True", "ResolvedRefs")
    };
    for (kind, name) in [
        ("TCPRoute", "pp-a"),
        ("UDPRoute", "pp-a"),
        ("TLSRoute", "pp-a-passthrough"),
    ] {
        let route = fetch_resource_status(ctx, kind, "edgion-test", name)
            .await
            .map_err(anyhow::Error::msg)?;
        ensure!(
            parent_entry_has(&route, "edgion-test", "pp-a", "Accepted", "True", "Accepted"),
            "{kind}/{name} lost parent acceptance"
        );
        ensure!(
            parent_entry_has(&route, "edgion-test", "pp-a", "ResolvedRefs", status, reason),
            "{kind}/{name} expected ResolvedRefs={status} ({reason})"
        );
    }
    Ok(())
}

async fn source_status(ctx: &TestContext, invalid: bool) -> Result<()> {
    for (name, expected) in [
        ("pp-mock", true),
        ("pp-dsl", !invalid),
        ("pp-waf", !invalid),
        ("pp-response", true),
        ("pp-body", true),
        ("pp-async", false),
    ] {
        let resource = fetch_resource_status(ctx, "EdgionPlugins", "edgion-test", name)
            .await
            .map_err(anyhow::Error::msg)?;
        let local_status = controller_local_status(&resource["status"], "edgion.io/gateway-controller")
            .context("source status has no Edgion controller observation")?;
        let conditions = local_status["conditions"]
            .as_array()
            .context("source status has no conditions")?;
        ensure!(
            !conditions
                .iter()
                .any(|condition| condition["type"] == "PluginPolicyRestricted"),
            "shared source carries a global policy marker"
        );
        ensure!(
            conditions.iter().any(|condition| condition["type"] == "Accepted"
                && condition["status"] == if expected { "True" } else { "False" }),
            "unexpected source Accepted condition for {name}"
        );
    }
    Ok(())
}

pub(crate) async fn gateway_objects(ctx: &TestContext, kind: &str) -> Result<Vec<serde_json::Value>> {
    let gateway =
        std::env::var("EDGION_TEST_GATEWAY_ADMIN_URL").unwrap_or_else(|_| policy_http_url(&ctx.target_host, 12001, ""));
    let mut request = ctx.http_client.get(format!("{gateway}/configclient/{kind}/list"));
    if let Ok(token) = std::env::var("EDGION_GATEWAY_ADMIN_TOKEN") {
        request = request.bearer_auth(token);
    }
    let mut response: serde_json::Value = request.send().await?.error_for_status()?.json().await?;
    ensure!(response["success"] == true, "Gateway cache query failed");
    let objects = response["data"]
        .as_array_mut()
        .context("Gateway cache query has no resource array")?;
    Ok(std::mem::take(objects))
}

impl TestSuite for PolicySuite {
    fn name(&self) -> &str {
        "PluginPolicyDynamic"
    }
    fn port_key(&self) -> Option<&str> {
        Some("PluginPolicy")
    }
    fn test_cases(&self) -> Vec<TestCase> {
        let phase = *self;
        vec![TestCase::new(
            "scoped_policy",
            "Observe both classes, all HTTP stages and new stream/TLS admissions",
            move |ctx| {
                Box::pin(async move {
                    let started = Instant::now();
                    let result = async {
                        // Establish both foreign targets before changing the attachment.
                        // Missing resources would otherwise produce the same denial.
                        if matches!(phase.a, Outcome::LocalAttachment | Outcome::ForeignAttachment) {
                            stream_route_status(&ctx, matches!(phase.a, Outcome::ForeignAttachment)).await?;
                            let gateway = fetch_resource_status(&ctx, "Gateway", "edgion-test", "pp-a")
                                .await
                                .map_err(anyhow::Error::msg)?;
                            let resolved = gateway["status"]["conditions"]
                                .as_array()
                                .and_then(|conditions| conditions.iter().find(|c| c["type"] == "ResolvedRefs"))
                                .context("Gateway has no ResolvedRefs condition")?;
                            if matches!(phase.a, Outcome::ForeignAttachment) {
                                ensure!(
                                    resolved["status"] == "False" && resolved["reason"] == "InvalidPluginsRef",
                                    "Gateway did not report the foreign attachment"
                                );
                            } else {
                                ensure!(resolved["status"] == "True", "local Gateway references did not recover");
                            }
                            for &(kind, name) in FOREIGN_TARGETS {
                                ensure!(
                                    gateway_objects(&ctx, kind).await?.iter().any(|object| {
                                        object["metadata"]["namespace"] == "edgion-default"
                                            && object["metadata"]["name"] == name
                                    }),
                                    "foreign target {kind}/{name} has not reached the Gateway"
                                );
                            }
                        }
                        for (label, http, tcp, tls, passthrough, outcome, host) in [
                            ("a", 58330, 58331, 58334, 58335, phase.a, "pp-a.example.com"),
                            ("b", 58332, 58333, 58336, 58337, phase.b, "pp-b.example.com"),
                        ] {
                            if matches!(outcome, Outcome::MissingConfig | Outcome::Retargeted) {
                                withdrawn_http(&ctx, outcome).await?;
                            } else if matches!(outcome, Outcome::LocalAttachment | Outcome::ForeignAttachment) {
                                http_probe(&ctx, label, http, "body", outcome).await?;
                            } else {
                                for path in ["mock", "dsl", "waf", "response", "body", "async"] {
                                    http_probe(&ctx, label, http, path, outcome).await?;
                                }
                            }
                            let allowed =
                                matches!(outcome, Outcome::Allowed | Outcome::Bypass | Outcome::LocalAttachment);
                            ensure!(
                                tcp_probe(&ctx, tcp).await? == allowed,
                                "{label}: incorrect TCP admission"
                            );
                            let udp = udp_socket(&ctx, if label == "a" { 58338 } else { 58339 }).await?;
                            udp_echo(&udp, allowed).await?;
                            if crate::suites::tls_route::tls_route_terminate_tests_enabled() {
                                ensure!(
                                    probe_tls_policy(&ctx, tls, host, false).await? == allowed,
                                    "{label}: incorrect TLS terminate admission"
                                );
                            }
                            ensure!(
                                probe_tls_policy(&ctx, passthrough, host, true).await? == allowed,
                                "{label}: incorrect TLS passthrough admission"
                            );
                        }
                        source_status(&ctx, phase.invalid_sources).await
                    }
                    .await;
                    match result {
                        Ok(()) => TestResult::passed(started.elapsed()),
                        Err(error) => TestResult::failed(started.elapsed(), format!("{error:#}")),
                    }
                })
            },
        )
        .with_timeout(Duration::from_secs(45))]
    }
}

pub struct AbsentSuite;

impl TestSuite for AbsentSuite {
    fn name(&self) -> &str {
        "PluginPolicyCleanup"
    }
    fn test_cases(&self) -> Vec<TestCase> {
        vec![TestCase::new(
            "owned_resources_absent",
            "Old policy generations and bindings leave the Gateway",
            |ctx| {
                Box::pin(async move {
                    let started = Instant::now();
                    let result = async {
                        for kind in [
                            "gateway",
                            "gatewayclass",
                            "edgiongatewayconfig",
                            "edgionconfigdata",
                            "linksys",
                            "edgionplugins",
                            "edgionstreamplugins",
                            "httproute",
                            "tcproute",
                            "udproute",
                            "tlsroute",
                            "edgiontls",
                            "service",
                            "endpointslice",
                        ] {
                            let objects = gateway_objects(&ctx, kind).await?;
                            ensure!(
                                !objects.iter().any(|object| {
                                    let name = object["metadata"]["name"].as_str().unwrap_or_default();
                                    if object["metadata"]["namespace"] == "edgion-default" {
                                        return FOREIGN_TARGETS.contains(&(kind, name));
                                    }
                                    (matches!(
                                        name,
                                        "pp-backend"
                                            | "pp-a"
                                            | "pp-b"
                                            | "pp-mock"
                                            | "pp-webhook"
                                            | "pp-unbound"
                                            | "pp-dsl"
                                            | "pp-waf"
                                            | "pp-origin"
                                            | "pp-response"
                                            | "pp-body"
                                            | "pp-async"
                                            | "pp-stream"
                                            | "pp-a-terminate"
                                            | "pp-b-terminate"
                                            | "pp-a-passthrough"
                                            | "pp-b-passthrough"
                                    ) || object["metadata"]["labels"]["kubernetes.io/service-name"] == "pp-backend")
                                        && object["metadata"]["namespace"]
                                            .as_str()
                                            .is_none_or(|ns| ns == "edgion-test")
                                }),
                                "owned {kind} remained after cleanup"
                            );
                        }
                        Ok::<_, anyhow::Error>(())
                    }
                    .await;
                    match result {
                        Ok(()) => TestResult::passed(started.elapsed()),
                        Err(error) => TestResult::failed(started.elapsed(), format!("{error:#}")),
                    }
                })
            },
        )]
    }
}
