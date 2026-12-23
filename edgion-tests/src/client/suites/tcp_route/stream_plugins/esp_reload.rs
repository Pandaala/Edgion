// TCPRoute EdgionStreamPlugins hot-reload dynamic-scenario phase suites.
//
// One TCPRoute listener exercises ACL changes and local source-IP rate changes.
// Every allowed connection must echo. Denials require EOF or reset after connect.

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct TcpEspReloadAllowTestSuite;

impl TcpEspReloadAllowTestSuite {
    fn test_allow_echo() -> TestCase {
        TestCase::new(
            "tcp_esp_reload_allow_echo",
            "An admitted TCP connection should echo the exact payload",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let addr = (ctx.target_host.as_str(), ctx.tcp_port);
                    const TEST_DATA: &[u8] = b"Hello EspReload";

                    match tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr)).await {
                        Ok(Ok(mut stream)) => {
                            if let Err(e) = stream.write_all(TEST_DATA).await {
                                return TestResult::failed(start.elapsed(), format!("Write failed: {}", e));
                            }
                            let mut buf = [0u8; TEST_DATA.len()];
                            match tokio::time::timeout(Duration::from_secs(3), stream.read_exact(&mut buf)).await {
                                Ok(Ok(_)) if buf == TEST_DATA => {
                                    TestResult::passed_with_message(start.elapsed(), "TCP echo succeeded".to_string())
                                }
                                Ok(Ok(_)) => TestResult::failed(
                                    start.elapsed(),
                                    format!("Echo data mismatch ({} bytes)", buf.len()),
                                ),
                                Ok(Err(e)) => TestResult::failed(
                                    start.elapsed(),
                                    format!("Read failed: {} — ESP may be denying", e),
                                ),
                                Err(_) => TestResult::failed(start.elapsed(), "Read timed out".to_string()),
                            }
                        }
                        Ok(Err(e)) => TestResult::failed(
                            start.elapsed(),
                            format!("Connection refused (should be allowed): {}", e),
                        ),
                        Err(_) => {
                            TestResult::failed(start.elapsed(), "Connection timed out (should be allowed)".to_string())
                        }
                    }
                })
            },
        )
    }
}

impl TestSuite for TcpEspReloadAllowTestSuite {
    fn name(&self) -> &str {
        "TcpEspReloadAllow"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![Self::test_allow_echo()]
    }
}

pub struct TcpEspReloadDenyTestSuite;

impl TcpEspReloadDenyTestSuite {
    fn test_deny_connection() -> TestCase {
        TestCase::new(
            "tcp_esp_reload_deny_connection",
            "A denied TCP connection should close after establishment",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    match crate::suites::gateway::StreamPluginsTestSuite::expect_closed(&ctx.target_host, ctx.tcp_port)
                        .await
                    {
                        Ok(()) => TestResult::passed_with_message(start.elapsed(), "Connection closed by ESP".into()),
                        Err(error) => TestResult::failed(start.elapsed(), error),
                    }
                })
            },
        )
    }
}

impl TestSuite for TcpEspReloadDenyTestSuite {
    fn name(&self) -> &str {
        "TcpEspReloadDeny"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![Self::test_deny_connection()]
    }
}
