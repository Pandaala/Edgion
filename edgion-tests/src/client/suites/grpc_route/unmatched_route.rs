// Native gRPC routing across logical listeners sharing a socket.

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use async_trait::async_trait;
use std::time::Instant;
use tonic::transport::{Channel, Endpoint};
use tonic::Code;

use super::test::test_service_client::TestServiceClient;
use super::test::{HelloRequest, NumberRequest};

pub struct GrpcUnmatchedRouteTestSuite;

impl GrpcUnmatchedRouteTestSuite {
    async fn connect(ctx: &TestContext, host: Option<&str>) -> anyhow::Result<TestServiceClient<Channel>> {
        let mut endpoint = Endpoint::from_shared(format!("http://{}:{}", ctx.target_host, ctx.grpc_port))?;
        if let Some(host) = host.or(ctx.grpc_host.as_deref()) {
            endpoint = endpoint.origin(format!("http://{host}:{}", ctx.grpc_port).parse()?);
        }
        Ok(TestServiceClient::connect(endpoint).await?)
    }

    fn matched_method(name: &'static str, host: Option<&'static str>, route_marker: &'static str) -> TestCase {
        TestCase::new(name, "SayHello reaches the expected route and backend", move |ctx| {
            Box::pin(async move {
                let start = Instant::now();
                let result: anyhow::Result<()> = async {
                    let mut client = Self::connect(&ctx, host).await?;
                    let reply = client
                        .say_hello(HelloRequest {
                            name: "MatchedTest".into(),
                        })
                        .await?
                        .into_inner();
                    anyhow::ensure!(
                        reply.message.starts_with("Hello, MatchedTest!")
                            && reply.message.contains(&format!("x-unmatched-route={route_marker}")),
                        "Expected {route_marker} backend marker, got {:?}",
                        reply.message
                    );
                    Ok(())
                }
                .await;
                match result {
                    Ok(()) => TestResult::passed(start.elapsed()),
                    Err(err) => TestResult::failed(start.elapsed(), err.to_string()),
                }
            })
        })
    }

    fn denied_http_fallback() -> TestCase {
        TestCase::new(
            "grpc_hostless_http_fallback_denied",
            "The catch-all listener rejects the hostless HTTPRoute namespace",
            |ctx| {
                Box::pin(async move {
                    let start = Instant::now();
                    let result: anyhow::Result<()> = async {
                        let mut client = Self::connect(&ctx, Some("denied-http.example.com")).await?;
                        match client.say_hello(HelloRequest { name: "Denied".into() }).await {
                            Err(status) if status.code() == Code::Unimplemented => Ok(()),
                            Err(status) => anyhow::bail!("Expected UNIMPLEMENTED, got {status}"),
                            Ok(reply) => {
                                anyhow::bail!("Unauthorized fallback reached backend: {:?}", reply.into_inner())
                            }
                        }
                    }
                    .await;
                    match result {
                        Ok(()) => TestResult::passed(start.elapsed()),
                        Err(err) => TestResult::failed(start.elapsed(), err.to_string()),
                    }
                })
            },
        )
    }

    fn unmatched_method(name: &'static str, host: Option<&'static str>, http_fallback: bool) -> TestCase {
        TestCase::new(
            name,
            "Unmatched StreamNumbers respects the listener grant",
            move |ctx| {
                Box::pin(async move {
                    let start = Instant::now();
                    let result: anyhow::Result<()> = async {
                        let mut client = Self::connect(&ctx, host).await?;
                        let response = client.stream_numbers(NumberRequest { count: 1 }).await;
                        if http_fallback {
                            let mut stream = response?.into_inner();
                            anyhow::ensure!(
                                stream.message().await?.map(|item| item.number) == Some(1),
                                "Missing backend stream item"
                            );
                        } else {
                            match response {
                                Err(status) if status.code() == Code::Unimplemented => {}
                                Err(status) => anyhow::bail!("Expected Unimplemented, got {status}"),
                                Ok(_) => anyhow::bail!("Expected Unimplemented, reached a backend"),
                            }
                        }
                        Ok(())
                    }
                    .await;
                    match result {
                        Ok(()) => TestResult::passed(start.elapsed()),
                        Err(err) => TestResult::failed(start.elapsed(), err.to_string()),
                    }
                })
            },
        )
    }
}

#[async_trait]
impl TestSuite for GrpcUnmatchedRouteTestSuite {
    fn name(&self) -> &str {
        "GRPCRoute/UnmatchedRoute"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        let granted = Some("granted-grpc.example.com");
        let fallback = Some("http-fallback.example.com");
        vec![
            Self::matched_method("grpc_matched_method", None, "explicit-grpc"),
            Self::unmatched_method("grpc_unmatched_method", None, false),
            Self::matched_method("grpc_hostless_allowed_listener", granted, "hostless-grpc"),
            Self::unmatched_method("grpc_hostless_allowed_listener_unmatched", granted, false),
            Self::matched_method("grpc_http_route_disjoint_hostname", fallback, "http-fallback"),
            Self::unmatched_method("grpc_hostless_denied_listener_unmatched", fallback, true),
            Self::matched_method(
                "grpc_hostless_http_fallback_allowed",
                Some("granted-http.example.com"),
                "hostless-http",
            ),
            Self::denied_http_fallback(),
        ]
    }
}
