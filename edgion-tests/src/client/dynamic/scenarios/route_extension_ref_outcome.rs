//! Preserve selected ExtensionRef failures through ordinary publication and child-only updates.

use super::ai_backend_cleanup::{cleanup_resources, run_with_cleanup};
use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::{status, ScenarioCtx};
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::suites::grpc_route::test::{test_service_client::TestServiceClient, HelloRequest};
use crate::suites::status::helpers::fetch_resource_status;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const NAME: &str = "route-extension-outcome";
const ROOT_NS: &str = "edgion-default";
const CHILD_NS: &str = "edgion-test";

#[derive(Clone, Copy)]
enum Protocol {
    Http,
    Grpc,
}

impl Protocol {
    fn kind(self) -> &'static str {
        match self {
            Self::Http => "HTTPRoute",
            Self::Grpc => "GRPCRoute",
        }
    }

    fn host(self) -> &'static str {
        match self {
            Self::Http => "http.extension-outcome.test",
            Self::Grpc => "grpc.extension-outcome.test",
        }
    }

    fn first_port(self) -> u16 {
        match self {
            Self::Http => 30001,
            Self::Grpc => 30021,
        }
    }
}

async fn apply(ctx: &TestContext, kind: &str, namespace: &str, spec: Value) -> Result<()> {
    let api = if kind == "EdgionPlugins" {
        "edgion.io/v1"
    } else {
        "gateway.networking.k8s.io/v1"
    };
    let value = json!({"apiVersion":api, "kind":kind, "metadata":{"name":NAME,"namespace":namespace}, "spec":spec});
    ctx.apply_yaml(&serde_saphyr::to_string(&value)?)
        .await
        .map_err(anyhow::Error::msg)
}

fn header(name: &str, value: &str) -> Value {
    json!({"name":name,"value":value})
}

async fn setup(ctx: &TestContext) -> Result<()> {
    for (ns, owner) in [(ROOT_NS, "parent"), (CHILD_NS, "child")] {
        let set = [header("x-extension-owner", owner)];
        apply(
            ctx,
            "EdgionPlugins",
            ns,
            json!({"requestPlugins":[{"type":"ProxyRewrite","config":{"headers":{"set":set}}}]}),
        )
        .await?;
    }
    for protocol in [Protocol::Http, Protocol::Grpc] {
        let target =
            json!({"group":"gateway.networking.k8s.io","kind":protocol.kind(),"namespace":CHILD_NS,"name":NAME});
        let scope = match protocol {
            Protocol::Http => json!({"path":{"type":"PathPrefix","value":"/"}}),
            Protocol::Grpc => json!({"method":{"type":"Exact","service":"test.TestService"}}),
        };
        apply(
            ctx,
            protocol.kind(),
            ROOT_NS,
            json!({
                "parentRefs":[{"name":"edgion-plugins-gateway","namespace":"edgion-test"}],
                "hostnames":[protocol.host()], "rules":[{"matches":[scope],"backendRefs":[target]}]
            }),
        )
        .await?;
    }
    Ok(())
}

fn parent(protocol: Protocol) -> Value {
    json!({"group":"gateway.networking.k8s.io","kind":protocol.kind(),"namespace":ROOT_NS,"name":NAME})
}

async fn update_child(ctx: &TestContext, protocol: Protocol, repaired: bool) -> Result<()> {
    let (group, kind) = match (repaired, protocol) {
        (true, _) => ("edgion.io", "EdgionPlugins"),
        (false, Protocol::Http) => ("edgion.io", "UnknownPlugin"),
        (false, Protocol::Grpc) => ("unknown.example", "EdgionPlugins"),
    };
    let extension = json!({"type":"ExtensionRef","extensionRef":{"group":group,"kind":kind,"name":NAME}});
    let tagged =
        |value| json!({"type":"RequestHeaderModifier","requestHeaderModifier":{"set":[header("x-route-slot",value)]}});
    let backend = json!({"name":NAME,"port":protocol.first_port(),"weight":1});
    let mut filtered = json!({"name":NAME,"port":protocol.first_port()+1,"weight":1});
    filtered["filters"] = json!([extension]);
    let mut plain = backend.clone();
    plain["filters"] = json!([tagged("plain")]);
    let matches = |value| json!([{"headers":[header("x-outcome-case",value)]}]);
    apply(
        ctx,
        protocol.kind(),
        CHILD_NS,
        json!({"parentRefs":[parent(protocol)],"rules":[
            {"matches":matches("rule"),"filters":[extension],"backendRefs":[backend]},
            {"matches":matches("weighted"),"backendRefs":[plain,filtered]},
            {"filters":[tagged("sibling")],"backendRefs":[backend]}
        ]}),
    )
    .await
}

#[derive(Debug, Eq, PartialEq)]
enum Outcome {
    ExtensionError,
    ChildPlugin,
    PlainBackend,
    SiblingRule,
}

fn served(body: &str, separator: &str) -> Result<Outcome> {
    for (name, value, outcome) in [
        ("x-extension-owner", "child", Outcome::ChildPlugin),
        ("x-route-slot", "plain", Outcome::PlainBackend),
        ("x-route-slot", "sibling", Outcome::SiblingRule),
    ] {
        if body.contains(&format!("{name}{separator}{value}")) {
            return Ok(outcome);
        }
    }
    anyhow::bail!("backend did not echo the selected child plugin or backend marker: {body}")
}

async fn check_protocol(ctx: &TestContext, protocol: Protocol, repaired: bool) -> Result<()> {
    let kind = protocol.kind();
    let resource = fetch_resource_status(ctx, kind, CHILD_NS, NAME)
        .await
        .map_err(anyhow::Error::msg)?;
    let attachment = serde_json::from_value(parent(protocol))?;
    ensure!(
        status::has_condition(
            &resource,
            kind,
            &attachment,
            "Accepted",
            "True",
            Some("DelegationAccepted")
        )?,
        "child lost its parent"
    );
    let (resolved, reason) = if repaired {
        ("True", None)
    } else {
        ("False", Some("InvalidKind"))
    };
    ensure!(
        status::has_condition(&resource, kind, &attachment, "ResolvedRefs", resolved, reason)?,
        "unexpected child status: {}",
        resource["status"]
    );

    let endpoint = tonic::transport::Endpoint::from_shared(ctx.http_url())?
        .origin(format!("http://{}", protocol.host()).parse()?)
        .timeout(Duration::from_secs(2));
    let channel = endpoint.connect_lazy();
    let probe = |case: &'static str| {
        let channel = channel.clone();
        async move {
            match protocol {
                Protocol::Http => {
                    let response = ctx
                        .http_client
                        .get(format!("{}/echo", ctx.http_url()))
                        .header("host", protocol.host())
                        .header("x-outcome-case", case)
                        .send()
                        .await?;
                    let status = response.status();
                    let body = response.text().await?;
                    if status == 500 && body == r#"{"message":"Internal gateway error"}"# {
                        return Ok(Outcome::ExtensionError);
                    }
                    ensure!(status == 200, "unexpected HTTP response: {status} {body}");
                    served(&body, ": ")
                }
                Protocol::Grpc => {
                    let mut client = TestServiceClient::new(channel);
                    let mut request = tonic::Request::new(HelloRequest { name: "Outcome".into() });
                    request.metadata_mut().insert("x-outcome-case", case.parse()?);
                    match client.say_hello(request).await {
                        Ok(reply) => served(&reply.into_inner().message, "="),
                        Err(status) if status.code() == tonic::Code::Internal && status.message() == "internal" => {
                            Ok(Outcome::ExtensionError)
                        }
                        Err(status) => Err(status.into()),
                    }
                }
            }
        }
    };
    let affected = if repaired {
        Outcome::ChildPlugin
    } else {
        Outcome::ExtensionError
    };
    ensure!(probe("sibling").await? == Outcome::SiblingRule, "{kind} sibling failed");
    let rule = probe("rule").await?;
    ensure!(rule == affected, "{kind} rule selected {rule:?}, expected {affected:?}");
    let mut seen_affected = false;
    let mut seen_plain = false;
    for _ in 0..32 {
        let selected = probe("weighted").await?;
        if selected == affected {
            seen_affected = true;
        } else if selected == Outcome::PlainBackend {
            seen_plain = true;
        } else {
            anyhow::bail!("{kind} weighted rule selected {selected:?}, expected {affected:?} or plain backend");
        }
        if seen_affected && seen_plain {
            return Ok(());
        }
    }
    anyhow::bail!("{kind} failed to exercise both equal-weight backends (affected={seen_affected}, plain={seen_plain})")
}

struct OutcomeSuite(bool);
impl TestSuite for OutcomeSuite {
    fn name(&self) -> &str {
        "Route ExtensionRef request outcome"
    }
    fn test_cases(&self) -> Vec<TestCase> {
        let repaired = self.0;
        [Protocol::Http, Protocol::Grpc]
            .into_iter()
            .map(|protocol| {
                TestCase::new(
                    protocol.kind(),
                    "Verify delegated rule and selected backend outcomes",
                    move |ctx| {
                        Box::pin(async move {
                            let start = Instant::now();
                            match check_protocol(&ctx, protocol, repaired).await {
                                Ok(()) => TestResult::passed(start.elapsed()),
                                Err(error) => TestResult::failed(start.elapsed(), format!("{error:#}")),
                            }
                        })
                    },
                )
            })
            .collect()
    }
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        let resources = ["HTTPRoute", "GRPCRoute", "EdgionPlugins"]
            .into_iter()
            .flat_map(|kind| [ROOT_NS, CHILD_NS].map(|ns| (kind, ns, NAME)))
            .collect::<Vec<_>>();
        run_with_cleanup(
            cleanup_resources(&ctx, &resources),
            async {
                setup(&ctx.test_ctx).await?;
                for (phase, repaired) in [("unresolved", false), ("repaired", true)] {
                    for protocol in [Protocol::Http, Protocol::Grpc] {
                        update_child(&ctx.test_ctx, protocol, repaired).await?;
                    }
                    ctx.wait_phase(SCENARIO, phase, Duration::from_secs(20)).await?;
                }
                Ok(())
            },
            |_| cleanup_resources(&ctx, &resources),
        )
        .await
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "RouteExtensionRefOutcome",
    conf_path: "HTTPRoute/DanglingExtensionRef",
    run,
    phases: &[
        PhaseSuite {
            name: "unresolved",
            factory: || Box::new(OutcomeSuite(false)),
        },
        PhaseSuite {
            name: "repaired",
            factory: || Box::new(OutcomeSuite(true)),
        },
    ],
};
