//! Protocol, TCP ownership and shared HTTP policy conflicts preserve healthy listeners and recover.
use super::ai_backend_cleanup::{combine_outcomes, delete_applied_resources, run_with_cleanup};
use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::status::attachment_conditions;
use crate::dynamic::ScenarioCtx;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::port_config::{PortConfig, PortKind};
use anyhow::{ensure, Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NAMESPACE: &str = "edgion-test";
const TCP_RECOVERY: &str = "shared-policy-tcp-recovery";
const TCP_PENDING: &str = "shared-policy-tcp-pending";
const HTTP_DUPLICATE: &str = "shared-policy-duplicate";
const TCP_GATEWAY: &str = "bootstrap/tcp-recovery.yaml";
const GATEWAY_A: &str = "bootstrap/gateway-a.yaml";
const CONVERGENCE: Duration = Duration::from_secs(20);
#[derive(Clone, Copy)]
enum TcpBackend {
    Echo,
    Http,
    Closed,
}
#[derive(Clone, Copy)]
enum Phase {
    Compatible(TcpBackend),
    ProtocolConflict,
    Duplicate,
    Rejected,
    Released,
}

#[derive(Clone, Copy)]
enum TcpRecovery {
    Empty,
    Invalid,
    Rejected { with_route: bool, pending: bool },
    Forwarding(&'static [u8]),
}

async fn probe(ctx: &TestContext, host: &str, port: u16, expected: u16) -> Result<()> {
    let response = ctx
        .http_client
        .get(format!("http://{}:{port}/health", ctx.target_host))
        .header("Host", format!("shared-policy-{host}.sandbox.example.com"))
        .timeout(Duration::from_secs(3))
        .send()
        .await?;
    ensure!(
        response.status().as_u16() == expected,
        "Gateway {host} port {port}: expected {expected}, got {}",
        response.status()
    );
    Ok(())
}

async fn probe_tcp(ctx: &TestContext, port: u16, backend: TcpBackend) -> Result<()> {
    // Raw TCP carries the same request to the echo server or the HTTP server.
    const REQUEST: &[u8] = b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    probe_tcp_request(ctx, port, backend, REQUEST).await
}

async fn probe_tcp_request(ctx: &TestContext, port: u16, backend: TcpBackend, request: &[u8]) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut stream = tokio::net::TcpStream::connect((ctx.target_host.as_str(), port)).await?;
        if matches!(backend, TcpBackend::Closed) {
            // The retained socket must close without a byte from either backend.
            let response = async {
                stream.write_all(request).await?;
                stream.read(&mut [0u8; 1]).await
            }
            .await;
            return match response {
                Ok(0) => Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    Ok(())
                }
                Ok(_) => anyhow::bail!("unexpected TCP forwarding on port {port}"),
                Err(error) => Err(error.into()),
            };
        }
        let expected = if matches!(backend, TcpBackend::Http) {
            b"HTTP/1.1 200 ".as_slice()
        } else {
            request
        };
        stream.write_all(request).await?;
        let mut response = vec![0; expected.len()];
        stream.read_exact(&mut response).await?;
        ensure!(response == expected, "wrong TCP backend on port {port}");
        Ok(())
    })
    .await
    .context("TCP owner probe timed out")?
}

// The data-plane projection is exactly the Controller status shipped by conf_sync.
async fn published(ctx: &TestContext, kind: &str) -> Result<Value> {
    let gateway_url =
        std::env::var("EDGION_TEST_GATEWAY_ADMIN_URL").unwrap_or_else(|_| format!("http://{}:12001", ctx.target_host));
    let url = format!("{}/configclient/{kind}/list", gateway_url.trim_end_matches('/'));
    let mut request = ctx.http_client.get(url).timeout(Duration::from_secs(3));
    if let Some(token) = std::env::var("EDGION_GATEWAY_ADMIN_TOKEN")
        .ok()
        .or_else(|| ctx.admin_token.clone())
    {
        request = request.bearer_auth(token);
    }
    Ok(request.send().await?.error_for_status()?.json().await?)
}

fn resource<'a>(body: &'a Value, namespace: &str, name: &str) -> Result<&'a Value> {
    body["data"]
        .as_array()
        .context("missing resource list")?
        .iter()
        .find(|item| item["metadata"]["namespace"] == namespace && item["metadata"]["name"] == name)
        .with_context(|| format!("missing published resource {namespace}/{name}"))
}

fn assert_accepted(route: &Value, parent: Value) -> Result<()> {
    let observation = json!({"metadata": route["metadata"], "status": route["spec"]["currentStatus"]});
    let conditions = attachment_conditions(&observation, "parents", "parentRef", &serde_json::from_value(parent)?)?;
    ensure!(
        conditions.iter().any(|c| c["type"] == "Accepted"
            && c["status"] == "True"
            && c["observedGeneration"] == route["metadata"]["generation"]),
        "listener admission rejected route {}",
        route["metadata"]["name"]
    );
    Ok(())
}

pub(super) fn listener_condition<'a>(gateway: &'a Value, name: &str, kind: &str) -> Result<&'a Value> {
    let mut listeners = gateway["spec"]["currentStatus"]["listeners"]
        .as_array()
        .context("missing published listener status")?
        .iter()
        .filter(|listener| listener["name"] == name);
    let listener = listeners.next().with_context(|| format!("missing listener {name}"))?;
    ensure!(listeners.next().is_none(), "duplicate listener status for {name}");
    current_condition(gateway, listener, name, kind)
}

fn current_condition<'a>(gateway: &Value, status: &'a Value, name: &str, kind: &str) -> Result<&'a Value> {
    let mut conditions = status["conditions"]
        .as_array()
        .with_context(|| format!("missing {name} conditions"))?
        .iter()
        .filter(|condition| condition["type"] == kind);
    let condition = conditions.next().with_context(|| format!("missing {name} {kind}"))?;
    ensure!(conditions.next().is_none(), "duplicate {name} {kind}");
    ensure!(
        condition["observedGeneration"] == gateway["metadata"]["generation"],
        "stale {name} {kind} condition"
    );
    Ok(condition)
}

fn assert_recovery_gateway(gateways: &Value, port: u16, phase: TcpRecovery) -> Result<()> {
    let gateway = resource(gateways, NAMESPACE, TCP_RECOVERY)?;
    let declarations = gateways["data"]
        .as_array()
        .context("missing Gateway list")?
        .iter()
        .filter_map(|item| item["spec"]["listeners"].as_array())
        .flatten()
        .filter(|listener| listener["port"] == port && listener["protocol"] == "TCP")
        .count();
    let accepted = current_condition(gateway, &gateway["spec"]["currentStatus"], TCP_RECOVERY, "Accepted")?;
    if let TcpRecovery::Rejected { pending, .. } = phase {
        ensure!(
            accepted["status"] == "False"
                && gateway["spec"]["listeners"].is_null()
                && declarations == usize::from(pending),
            "unexpected TCP declarations during rejection"
        );
        if pending {
            let peer = resource(gateways, NAMESPACE, TCP_PENDING)?;
            ensure!(
                peer["spec"]["sharedListenerAdmissionPending"] == true
                    && peer["spec"]["listeners"][0]["port"] == port
                    && listener_condition(peer, "stream", "Programmed")?["status"] == "True",
                "expected a pending-only TCP peer"
            );
        }
        return Ok(());
    }
    let invalid = matches!(phase, TcpRecovery::Invalid);
    ensure!(invalid || accepted["status"] == "True", "expected Gateway acceptance");
    let listener = &gateway["spec"]["listeners"][0];
    ensure!(
        declarations == 1
            && listener["port"] == port
            && listener["protocol"] == "TCP"
            && listener["allowedRoutes"]["kinds"][0]["kind"] == if invalid { "TLSRoute" } else { "TCPRoute" }
            && gateway["spec"]["resolvedInboundProxyProtocol"]["state"] == "disabled",
        "expected an isolated TCP recovery socket with inbound PROXY disabled"
    );
    ensure!(
        listener_condition(gateway, "stream", "Conflicted")?["status"] == "False"
            && listener_condition(gateway, "stream", "Programmed")?["status"] == if invalid { "False" } else { "True" },
        "unexpected TCP recovery listener admission"
    );
    if invalid {
        let refs = listener_condition(gateway, "stream", "ResolvedRefs")?;
        ensure!(
            refs["status"] == "False" && refs["reason"] == "InvalidRouteKinds",
            "expected invalid route kinds on the retained TCP listener"
        );
    }

    Ok(())
}

async fn assert_tcp_recovery(ctx: &TestContext, phase: TcpRecovery) -> Result<()> {
    let port = PortConfig::load()
        .map_err(anyhow::Error::msg)?
        .require_port("Gateway/SharedHttpPolicyAdmission/TcpRecovery", PortKind::Tcp)
        .map_err(anyhow::Error::msg)?;
    assert_recovery_gateway(&published(ctx, "Gateway").await?, port, phase)?;
    let routes = published(ctx, "TCPRoute").await?;
    let key = format!("0.0.0.0:{port}/TCP");
    if let TcpRecovery::Forwarding(payload) = phase {
        let route = resource(&routes, NAMESPACE, TCP_RECOVERY)?;
        assert_accepted(route, json!({"name": TCP_RECOVERY, "sectionName": "stream"}))?;
        ensure!(
            route["spec"]["resolvedListeners"] == json!([key]),
            "wrong recovery socket"
        );
        probe_tcp_request(ctx, port, TcpBackend::Echo, payload).await
    } else {
        // A cached route could keep the manager alive even if the sole declaration were lost.
        if matches!(phase, TcpRecovery::Rejected { with_route: true, .. }) {
            let route = resource(&routes, NAMESPACE, TCP_RECOVERY)?;
            ensure!(
                route["spec"]["resolvedListeners"].is_null() && route["spec"]["resolvedListenerAttachments"].is_null(),
                "expected the existing TCPRoute to lose its attachments"
            );
        } else {
            ensure!(
                resource(&routes, NAMESPACE, TCP_RECOVERY).is_err(),
                "echo route still present"
            );
        }
        let routes = routes["data"].as_array().context("missing TCPRoute list")?;
        for route in routes {
            ensure!(
                !route["spec"]["resolvedListeners"]
                    .as_array()
                    .is_some_and(|keys| keys.iter().any(|entry| entry == &key)),
                "unexpected TCPRoute on the empty recovery socket"
            );
        }
        probe_tcp(ctx, port, TcpBackend::Closed).await
    }
}

async fn assert_web_withdrawn(ctx: &TestContext) -> Result<()> {
    let port = PortConfig::load()
        .map_err(anyhow::Error::msg)?
        .require_port("Gateway/SharedHttpPolicyAdmission/Healthy", PortKind::Http)
        .map_err(anyhow::Error::msg)?;
    let gateways = published(ctx, "Gateway").await?;
    let owner = resource(&gateways, NAMESPACE, "shared-policy-b")?;
    let pending = resource(&gateways, NAMESPACE, "shared-policy-unusable")?;
    ensure!(
        current_condition(owner, &owner["spec"]["currentStatus"], "shared-policy-b", "Accepted")?["status"] == "False"
            && owner["spec"]["listeners"].is_null()
            && pending["spec"]["sharedListenerAdmissionPending"] == true
            && listener_condition(pending, "pending-web", "Programmed")?["status"] == "True",
        "expected a withdrawn HTTP owner and a pending peer"
    );
    probe_tcp(ctx, port, TcpBackend::Closed).await
}

async fn assert_phase(ctx: &TestContext, phase: Phase) -> Result<()> {
    let ports = PortConfig::load().map_err(anyhow::Error::msg)?;
    let shared = ports
        .require_port("Gateway/SharedHttpPolicyAdmission", PortKind::Http)
        .map_err(anyhow::Error::msg)?;
    let healthy = ports
        .require_port("Gateway/SharedHttpPolicyAdmission/Healthy", PortKind::Http)
        .map_err(anyhow::Error::msg)?;
    let tcp = ports
        .require_port("Gateway/SharedHttpPolicyAdmission", PortKind::Tcp)
        .map_err(anyhow::Error::msg)?;
    let rejected = matches!(phase, Phase::Rejected | Phase::ProtocolConflict | Phase::Duplicate);
    if !matches!(phase, Phase::Released) {
        probe(ctx, "a", shared, 200).await?;
    }
    probe(ctx, "b", shared, if rejected { 404 } else { 200 }).await?;
    probe(ctx, "b", healthy, 200).await?;
    let backend = match phase {
        Phase::Compatible(backend) => backend,
        Phase::ProtocolConflict | Phase::Rejected | Phase::Duplicate => TcpBackend::Closed,
        Phase::Released => TcpBackend::Http,
    };
    probe_tcp(ctx, tcp, backend).await?;
    let gateways = published(ctx, "Gateway").await?;
    let pending = resource(&gateways, NAMESPACE, "shared-policy-unusable")?;
    ensure!(
        pending["spec"]["sharedListenerAdmissionPending"] == true
            && listener_condition(pending, "stream", "Programmed")?["status"] == "True"
            && listener_condition(pending, "stream", "Conflicted")?["status"] == "False",
        "expected a natively valid TCP listener awaiting shared admission"
    );
    if !matches!(phase, Phase::Released) {
        let a = resource(&gateways, NAMESPACE, "shared-policy-a")?;
        let conflict = listener_condition(a, "stream", "Conflicted")?;
        ensure!(
            conflict["status"] == if rejected { "True" } else { "False" }
                && (!rejected || conflict["reason"] == "ListenerConflict"),
            "unexpected TCP conflict on Gateway A: {conflict}"
        );
        for kind in ["Accepted", "Programmed"] {
            ensure!(
                listener_condition(a, "stream", kind)?["status"] == if rejected { "False" } else { "True" },
                "unexpected TCP {kind} on Gateway A"
            );
        }
    }
    let gateway = resource(&gateways, NAMESPACE, "shared-policy-b")?;
    let listeners = gateway["spec"]["currentStatus"]["listeners"]
        .as_array()
        .context("missing published listener status")?;
    let names: &[&str] = match phase {
        Phase::Compatible(_) => &["shared", "healthy", "stream", "overlap"],
        Phase::ProtocolConflict => &["shared", "healthy", "stream", "tcp", "udp"],
        Phase::Rejected | Phase::Duplicate | Phase::Released => &["shared", "healthy", "stream"],
    };
    ensure!(listeners.len() == names.len(), "unexpected listener status count");
    for &name in names {
        let conflict = match (phase, name) {
            (Phase::Compatible(_), "stream" | "overlap") | (Phase::ProtocolConflict, "shared" | "tcp") => {
                Some("ProtocolConflict")
            }
            (Phase::Duplicate, "shared") | (Phase::ProtocolConflict | Phase::Rejected | Phase::Duplicate, "stream") => {
                Some("ListenerConflict")
            }
            _ => None,
        };
        let admitted = conflict.is_none() && !(name == "shared" && rejected);
        let conflicted = listener_condition(gateway, name, "Conflicted")?;
        ensure!(
            conflicted["status"] == if conflict.is_some() { "True" } else { "False" }
                && conflict.is_none_or(|reason| conflicted["reason"] == reason),
            "unexpected {name} conflict: {conflicted}"
        );
        for kind in ["Accepted", "Programmed"] {
            let condition = listener_condition(gateway, name, kind)?;
            ensure!(
                condition["status"] == if admitted { "True" } else { "False" },
                "unexpected {name} {kind}: {condition}"
            );
            if let Some(reason) = conflict {
                ensure!(
                    condition["reason"] == if kind == "Accepted" { reason } else { "Invalid" },
                    "unexpected {name} {kind} reason: {condition}"
                );
            }
        }
    }
    if matches!(phase, Phase::Duplicate) {
        let peer = resource(&gateways, NAMESPACE, HTTP_DUPLICATE)?;
        let accepted = listener_condition(peer, "shared", "Accepted")?;
        ensure!(
            accepted["status"] == "False" && accepted["reason"] == "ListenerConflict",
            "duplicate not rejected"
        );
    } else {
        ensure!(
            resource(&gateways, NAMESPACE, HTTP_DUPLICATE).is_err(),
            "temporary duplicate still published"
        );
    }
    if matches!(phase, Phase::Rejected) {
        let accepted = listener_condition(gateway, "shared", "Accepted")?;
        ensure!(
            accepted["reason"] == "SharedListenerPolicyConflict",
            "unexpected rejection: {accepted}"
        );
        ensure!(
            accepted["message"]
                .as_str()
                .unwrap_or_default()
                .contains("shared-policy-a"),
            "missing blocker identity"
        );
    }
    // Listener admission only changes traffic ownership. Ordinary Route
    // acceptance and parsed attachments remain valid throughout these phases.
    let routes = published(ctx, "HTTPRoute").await?;
    let route = resource(&routes, NAMESPACE, "shared-policy-b")?;
    ensure!(
        route["spec"]["resolvedListeners"]
            .as_array()
            .is_some_and(|keys| keys.len() == 2),
        "listener admission changed ordinary Route attachments"
    );
    assert_accepted(route, json!({"name": "shared-policy-b"}))?;
    let routes = published(ctx, "TCPRoute").await?;
    let attachment = |gateway: &str, listener: &str, port: u16| {
        json!({"gatewayNamespace": NAMESPACE, "gatewayName": gateway,
            "listenerName": listener, "listenerKey": format!("0.0.0.0:{port}/TCP")})
    };
    if let Phase::Compatible(backend) = phase {
        let other = ports
            .require_port("Gateway/SharedHttpPolicyAdmission/Healthy", PortKind::Tcp)
            .map_err(anyhow::Error::msg)?;
        let multi = resource(&routes, "edgion-default", "multi-shared-tcp")?;
        assert_accepted(multi, json!({"namespace": NAMESPACE, "name": "shared-policy-a"}))?;
        assert_accepted(
            multi,
            json!({"namespace": NAMESPACE, "name": "shared-policy-b", "sectionName": "stream"}),
        )?;
        // Only B contributes the shared port until A explicitly admits this namespace.
        let mut expected = vec![attachment("shared-policy-a", "other", other)];
        if matches!(backend, TcpBackend::Http) {
            expected.push(attachment("shared-policy-a", "stream", tcp));
        }
        expected.push(attachment("shared-policy-b", "stream", tcp));
        let actual = &multi["spec"]["resolvedListenerAttachments"];
        ensure!(
            actual.as_array() == Some(&expected),
            "unexpected multi-parent attachments: {actual}"
        );
        probe_tcp(ctx, other, TcpBackend::Http).await?;
    }
    for (name, parent) in [
        ("a-pending-tcp", "shared-policy-unusable"),
        ("a-shared-tcp", "shared-policy-b"),
        ("z-shared-tcp", "shared-policy-a"),
    ] {
        if parent == "shared-policy-a" {
            match phase {
                Phase::Released => continue,
                Phase::Compatible(TcpBackend::Closed | TcpBackend::Http) => {
                    ensure!(resource(&routes, NAMESPACE, name).is_err(), "echo route still present");
                    continue;
                }
                _ => {}
            }
        }
        let route = resource(&routes, NAMESPACE, name)?;
        assert_accepted(route, json!({"name": parent, "sectionName": "stream"}))?;
        ensure!(
            route["spec"]["resolvedListeners"] == json!([format!("0.0.0.0:{tcp}/TCP")])
                && route["spec"]["resolvedListenerAttachments"] == json!([attachment(parent, "stream", tcp)]),
            "missing ordinary TCP attachment for {name}"
        );
    }
    Ok(())
}
#[derive(Clone, Copy)]
enum AdmissionSuite {
    Shared(Phase),
    Recovery(TcpRecovery),
    WebWithdrawn,
}
impl TestSuite for AdmissionSuite {
    fn name(&self) -> &str {
        "SharedHttpPolicyAdmissionPhase"
    }
    fn test_cases(&self) -> Vec<TestCase> {
        let suite = *self;
        vec![TestCase::new(
            "shared_http_admission",
            "Conflicts withdraw only affected listeners and dependency requeue recovers them",
            move |ctx| {
                Box::pin(async move {
                    let start = Instant::now();
                    let result = match suite {
                        AdmissionSuite::Shared(phase) => assert_phase(&ctx, phase).await,
                        AdmissionSuite::Recovery(phase) => assert_tcp_recovery(&ctx, phase).await,
                        AdmissionSuite::WebWithdrawn => assert_web_withdrawn(&ctx).await,
                    };
                    match result {
                        Ok(()) => TestResult::passed(start.elapsed()),
                        Err(error) => TestResult::failed(start.elapsed(), format!("{error:#}")),
                    }
                })
            },
        )
        .with_timeout(Duration::from_secs(15))]
    }
}
fn compatible() -> Box<dyn TestSuite> {
    Box::new(AdmissionSuite::Shared(Phase::Compatible(TcpBackend::Echo)))
}
fn rejected() -> Box<dyn TestSuite> {
    Box::new(AdmissionSuite::Shared(Phase::Rejected))
}
fn released() -> Box<dyn TestSuite> {
    Box::new(AdmissionSuite::Shared(Phase::Released))
}
static PHASES: &[PhaseSuite] = &[
    PhaseSuite {
        name: "web_withdrawn",
        factory: || Box::new(AdmissionSuite::WebWithdrawn),
    },
    PhaseSuite {
        name: "tcp_empty",
        factory: || Box::new(AdmissionSuite::Recovery(TcpRecovery::Empty)),
    },
    PhaseSuite {
        name: "tcp_invalid",
        factory: || Box::new(AdmissionSuite::Recovery(TcpRecovery::Invalid)),
    },
    PhaseSuite {
        name: "tcp_recovered",
        factory: || Box::new(AdmissionSuite::Recovery(TcpRecovery::Forwarding(b"valid-kind"))),
    },
    PhaseSuite {
        name: "tcp_withdrawn",
        factory: || {
            Box::new(AdmissionSuite::Recovery(TcpRecovery::Rejected {
                with_route: true,
                pending: false,
            }))
        },
    },
    PhaseSuite {
        name: "tcp_pending",
        factory: || {
            Box::new(AdmissionSuite::Recovery(TcpRecovery::Rejected {
                with_route: true,
                pending: true,
            }))
        },
    },
    PhaseSuite {
        name: "tcp_restored",
        factory: || Box::new(AdmissionSuite::Recovery(TcpRecovery::Forwarding(b"retained-route"))),
    },
    PhaseSuite {
        name: "tcp_rejected_empty",
        factory: || {
            Box::new(AdmissionSuite::Recovery(TcpRecovery::Rejected {
                with_route: false,
                pending: false,
            }))
        },
    },
    PhaseSuite {
        name: "tcp_pending_empty",
        factory: || {
            Box::new(AdmissionSuite::Recovery(TcpRecovery::Rejected {
                with_route: false,
                pending: true,
            }))
        },
    },
    PhaseSuite {
        name: "tcp_added_after_repair",
        factory: || Box::new(AdmissionSuite::Recovery(TcpRecovery::Forwarding(b"new-route"))),
    },
    PhaseSuite {
        name: "compatible",
        factory: compatible,
    },
    PhaseSuite {
        name: "tcp_unmatched",
        factory: || Box::new(AdmissionSuite::Shared(Phase::Compatible(TcpBackend::Closed))),
    },
    PhaseSuite {
        name: "tcp_granted",
        factory: || Box::new(AdmissionSuite::Shared(Phase::Compatible(TcpBackend::Http))),
    },
    PhaseSuite {
        name: "protocol_conflict",
        factory: || Box::new(AdmissionSuite::Shared(Phase::ProtocolConflict)),
    },
    PhaseSuite {
        name: "duplicate",
        factory: || Box::new(AdmissionSuite::Shared(Phase::Duplicate)),
    },
    PhaseSuite {
        name: "rejected",
        factory: rejected,
    },
    PhaseSuite {
        name: "released",
        factory: released,
    },
];
// A previous client may have stopped between publishing and removing the duplicate.
async fn reset_shared(ctx: &ScenarioCtx) -> Result<()> {
    combine_outcomes([
        (
            "remove duplicate",
            delete_applied_resources(ctx, &[("Gateway", NAMESPACE, HTTP_DUPLICATE)]).await,
        ),
        ("restore shared owners", restore(ctx).await),
    ])
}

async fn restore(ctx: &ScenarioCtx) -> Result<()> {
    combine_outcomes([
        ("restore Gateway A", ctx.apply_dir(GATEWAY_A).await),
        ("restore Gateway B", ctx.apply_dir("bootstrap/gateway-b.yaml").await),
        ("restore echo route", ctx.apply_dir("bootstrap/z-shared-tcp.yaml").await),
    ])?;
    ctx.wait_phase(SCENARIO, "compatible", CONVERGENCE).await
}
async fn reset_tcp_recovery(ctx: &ScenarioCtx) -> Result<()> {
    combine_outcomes([
        (
            "remove pending peer",
            delete_applied_resources(ctx, &[("Gateway", NAMESPACE, TCP_PENDING)]).await,
        ),
        ("restore TCP listener", ctx.apply_dir(TCP_GATEWAY).await),
        (
            "remove temporary route",
            delete_applied_resources(ctx, &[("TCPRoute", NAMESPACE, TCP_RECOVERY)]).await,
        ),
    ])?;
    ctx.wait_phase(SCENARIO, "tcp_empty", CONVERGENCE).await
}

async fn recovery_uid(ctx: &ScenarioCtx) -> Result<Value> {
    let gateways = published(&ctx.test_ctx, "Gateway").await?;
    Ok(resource(&gateways, NAMESPACE, TCP_RECOVERY)?["metadata"]["uid"].clone())
}

async fn recover_tcp_listener(ctx: &ScenarioCtx) -> Result<()> {
    const ROUTE: &str = "updates/tcp-recovery/route.yaml";
    const REJECT: &str = "updates/tcp-recovery/infrastructure.yaml";
    run_with_cleanup(
        reset_tcp_recovery(ctx),
        async {
            let uid = recovery_uid(ctx).await?;
            ctx.apply_dir("updates/tcp-recovery/invalid.yaml").await?;
            ctx.wait_phase(SCENARIO, "tcp_invalid", CONVERGENCE).await?;
            ctx.apply_dir(TCP_GATEWAY).await?;
            ctx.wait_phase(SCENARIO, "tcp_empty", CONVERGENCE).await?;
            ctx.apply_dir(ROUTE).await?;
            ctx.wait_phase(SCENARIO, "tcp_recovered", CONVERGENCE).await?;

            ctx.apply_dir(REJECT).await?;
            ctx.wait_phase(SCENARIO, "tcp_withdrawn", CONVERGENCE).await?;
            ctx.apply_dir("updates/tcp-recovery/pending.yaml").await?;
            ctx.wait_phase(SCENARIO, "tcp_pending", CONVERGENCE).await?;
            delete_applied_resources(ctx, &[("Gateway", NAMESPACE, TCP_PENDING)]).await?;
            ctx.wait_phase(SCENARIO, "tcp_withdrawn", CONVERGENCE).await?;
            ensure!(recovery_uid(ctx).await? == uid, "TCP rejection replaced the Gateway");
            ctx.apply_dir(TCP_GATEWAY).await?;
            ctx.wait_phase(SCENARIO, "tcp_restored", CONVERGENCE).await?;
            ensure!(recovery_uid(ctx).await? == uid, "TCP recovery replaced the Gateway");

            reset_tcp_recovery(ctx).await?;
            ctx.apply_dir(REJECT).await?;
            ctx.wait_phase(SCENARIO, "tcp_rejected_empty", CONVERGENCE).await?;
            ctx.apply_dir("updates/tcp-recovery/pending.yaml").await?;
            ctx.wait_phase(SCENARIO, "tcp_pending_empty", CONVERGENCE).await?;
            delete_applied_resources(ctx, &[("Gateway", NAMESPACE, TCP_PENDING)]).await?;
            ctx.wait_phase(SCENARIO, "tcp_rejected_empty", CONVERGENCE).await?;
            ensure!(recovery_uid(ctx).await? == uid, "TCP rejection replaced the Gateway");
            ctx.apply_dir(TCP_GATEWAY).await?;
            ctx.wait_phase(SCENARIO, "tcp_empty", CONVERGENCE).await?;
            ctx.apply_dir(ROUTE).await?;
            ctx.wait_phase(SCENARIO, "tcp_added_after_repair", CONVERGENCE).await?;
            ensure!(recovery_uid(ctx).await? == uid, "TCP recovery replaced the Gateway");
            Ok(())
        },
        |_| reset_tcp_recovery(ctx),
    )
    .await
}

async fn recover_initially_missing_certificate(ctx: &ScenarioCtx) -> Result<()> {
    const CERT: &str = "shared-policy-recovery-cert";
    const HOST: &str = "gateway-tls.test.com";
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    ensure!(
        client.get("Secret", Some(NAMESPACE), CERT).await?.status().as_u16() == 404,
        "certificate Secret must be absent when the bootstrap listener starts"
    );
    let port = PortConfig::load()
        .map_err(anyhow::Error::msg)?
        .require_port("Gateway/SharedHttpPolicyAdmission/SecretRecovery", PortKind::Https)
        .map_err(anyhow::Error::msg)?;
    let address = tokio::net::lookup_host((ctx.test_ctx.target_host.as_str(), port))
        .await?
        .next()
        .context("Gateway host has no address")?;
    let https = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .no_proxy()
        .resolve(HOST, address)
        .timeout(Duration::from_secs(3))
        .build()?;
    let url = format!("https://{HOST}:{port}/health");
    let deadline = Instant::now() + CONVERGENCE;
    // Both declarations must compete as native failures, independent of cache order.
    loop {
        let mut not_programmed = true;
        for (name, listener, reason) in [
            ("shared-policy-tls", "https", "InvalidCertificateRef"),
            ("shared-policy-invalid-http", "web", "InvalidRouteKinds"),
        ] {
            let status_url = format!(
                "{}/configserver/Gateway?namespace={NAMESPACE}&name={name}",
                ctx.controller_url.trim_end_matches('/')
            );
            let mut request = ctx.test_ctx.http_client.get(status_url).timeout(Duration::from_secs(3));
            if let Some(token) = std::env::var("EDGION_ADMIN_TOKEN")
                .ok()
                .or_else(|| ctx.test_ctx.admin_token.clone())
            {
                request = request.bearer_auth(token);
            }
            let body: Value = request.send().await?.error_for_status()?.json().await?;
            let gateway = &body["data"];
            not_programmed &= listener_condition(gateway, listener, "Programmed")?["status"] == "False"
                && listener_condition(gateway, listener, "Conflicted")?["status"] == "False"
                && listener_condition(gateway, listener, "ResolvedRefs")?["reason"] == reason;
        }
        if not_programmed && https.get(&url).send().await.is_err() {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "expected competing native HTTP and HTTPS failures before certificate recovery"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let recovery = async {
        // Generate an owned certificate in either topology; never read redacted
        // Admin output or depend on a host-local generated fixture.
        let certificate = rcgen::generate_simple_self_signed(vec!["gateway-tls.test.com".into()])?;
        let secret = serde_json::json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": CERT, "namespace": NAMESPACE},
            "type": "kubernetes.io/tls",
            "data": {
                "tls.crt": base64::engine::general_purpose::STANDARD.encode(certificate.cert.pem()),
                "tls.key": base64::engine::general_purpose::STANDARD.encode(certificate.signing_key.serialize_pem())
            }
        });
        let response = client
            .create("Secret", Some(NAMESPACE), serde_saphyr::to_string(&secret)?)
            .await?;
        ensure!(response.status().is_success(), "certificate Secret creation failed");
        let deadline = Instant::now() + CONVERGENCE;
        loop {
            if https
                .get(&url)
                .send()
                .await
                .is_ok_and(|response| response.status().as_u16() == 200)
            {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "same-port HTTPS did not recover after Secret arrival"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let cleanup = client.delete("Secret", Some(NAMESPACE), CERT).await?;
    ensure!(
        cleanup.status().is_success() || cleanup.status().as_u16() == 404,
        "temporary certificate Secret deletion failed"
    );
    recovery
}
fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        let result = async {
            let local_process = if std::env::var("EDGION_TEST_K8S_MODE").as_deref() == Ok("true") {
                ensure!(
                    std::env::var("EDGION_TEST_GATEWAY_RESTART_GUARD").as_deref() == Ok("true"),
                    "Kubernetes recovery requires the runner Gateway restart guard"
                );
                None
            } else {
                let work_dir = std::env::var("EDGION_WORK_DIR").context("missing integration work directory")?;
                let pid_path = std::path::Path::new(&work_dir).join("pids/gateway.pid");
                let pid_before = tokio::fs::read_to_string(&pid_path).await?;
                Some((pid_path, pid_before))
            };
            recover_initially_missing_certificate(&ctx).await?;
            recover_tcp_listener(&ctx).await?;
            reset_shared(&ctx).await?;
            ctx.apply_dir("updates/web-recovery/rejected.yaml").await?;
            ctx.wait_phase(SCENARIO, "web_withdrawn", CONVERGENCE).await?;
            restore(&ctx).await?;
            if let Some((pid_path, pid_before)) = local_process {
                ensure!(
                    tokio::fs::read_to_string(pid_path).await? == pid_before,
                    "listener recovery restarted the Gateway"
                );
            }
            let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
            ensure!(
                client
                    .delete("TCPRoute", Some(NAMESPACE), "z-shared-tcp")
                    .await?
                    .status()
                    .is_success(),
                "echo route deletion failed"
            );
            ctx.wait_phase(SCENARIO, "tcp_unmatched", CONVERGENCE).await?;
            ctx.apply_dir("updates/grant").await?;
            ctx.wait_phase(SCENARIO, "tcp_granted", CONVERGENCE).await?;
            ctx.apply_dir(GATEWAY_A).await?;
            ctx.wait_phase(SCENARIO, "tcp_unmatched", CONVERGENCE).await?;
            restore(&ctx).await?;
            ctx.apply_dir("updates/protocol-conflict").await?;
            ctx.wait_phase(SCENARIO, "protocol_conflict", CONVERGENCE).await?;
            restore(&ctx).await?;
            ctx.apply_dir("updates").await?;
            ctx.wait_phase(SCENARIO, "rejected", CONVERGENCE).await?;
            ctx.apply_dir("updates/duplicate").await?;
            ctx.wait_phase(SCENARIO, "duplicate", CONVERGENCE).await?;
            delete_applied_resources(&ctx, &[("Gateway", NAMESPACE, HTTP_DUPLICATE)]).await?;
            ctx.wait_phase(SCENARIO, "rejected", CONVERGENCE).await?;
            restore(&ctx).await?;
            ctx.apply_dir("updates").await?;
            ctx.wait_phase(SCENARIO, "rejected", CONVERGENCE).await?;
            ensure!(
                client
                    .delete("Gateway", Some(NAMESPACE), "shared-policy-a")
                    .await?
                    .status()
                    .is_success(),
                "blocker deletion failed"
            );
            ctx.wait_phase(SCENARIO, "released", CONVERGENCE).await
        }
        .await;
        combine_outcomes([("scenario", result), ("final cleanup", reset_shared(&ctx).await)])
    })
}
pub static SCENARIO: &Scenario = &Scenario {
    id: "SharedHttpPolicyAdmission",
    conf_path: "Gateway/SharedHttpPolicyAdmission/DynamicTest",
    run,
    phases: PHASES,
};

#[cfg(test)]
#[path = "../../../../tests/unit/client/dynamic/scenarios/shared_http_policy_admission_test.rs"]
mod tests;
