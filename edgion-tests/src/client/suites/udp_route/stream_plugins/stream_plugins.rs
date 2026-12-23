// UDPRoute StreamPlugins Test Suite
//
// Tests that stream plugins on UDPRoute annotations are enforced per session at
// session creation (fail-close), mirroring the TCPRoute/StreamPlugins suite
// for the UDP path.
//
// Required config files (in edgion-tests/integration/conf/UDPRoute/StreamPlugins/):
// - 01_EdgionStreamPlugins_deny.yaml          # deny-all resource
// - 02_EdgionStreamPlugins_allow_localhost.yaml # allow 127.0.0.0/8 only
// - 03_Gateway.yaml                           # Gateway with 3 UDP listeners
// - 04_UDPRoute_allow_localhost.yaml          # UDPRoute with allow-localhost plugin
// - 05_UDPRoute_deny.yaml                     # UDPRoute with deny-all plugin
// - 06_UDPRoute_fail_close.yaml               # UDPRoute referencing a missing ESP
//
// Port allocation (from ports.json "UDPRoute/StreamPlugins"):
// - 31392 (udp): allow-localhost filter, then one local session per IP per 5s
// - 31393 (udp_filtered): deny-all filter
// - 31394 (udp_fail_close): UDPRoute referencing missing ESP (fail-close contract)
//
// UDP denial semantics: unlike TCP (EOF), UDP deny = no echo. The gateway drops the
// packet; the test sends a datagram and expects a timeout (no response).

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use crate::metrics_helper::{checked_counter_delta, checked_counter_value, MetricsClient};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

pub struct UdpStreamPluginsTestSuite;

fn is_k8s_mode() -> bool {
    std::env::var("EDGION_TEST_K8S_MODE")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

impl UdpStreamPluginsTestSuite {
    async fn expect_echo(socket: &UdpSocket, data: &[u8]) -> anyhow::Result<()> {
        let mut buf = [0u8; 1024];
        socket.send(data).await?;
        let n = tokio::time::timeout(Duration::from_secs(3), socket.recv(&mut buf)).await??;
        anyhow::ensure!(&buf[..n] == data, "Expected an exact UDP echo on the allowed session");
        Ok(())
    }

    async fn local_source_rejections(metrics: &MetricsClient) -> anyhow::Result<f64> {
        checked_counter_value(
            metrics.fetch_raw_metrics().await,
            "edgion_connection_rate_limit_rejected_total",
            &[("dimension", "source_ip"), ("stage", "local")],
        )
    }

    async fn verify_session_rate(ctx: &TestContext) -> anyhow::Result<()> {
        let bind_addr = if is_k8s_mode() { "0.0.0.0:0" } else { "127.0.0.1:0" };
        let target = (ctx.target_host.as_str(), ctx.udp_port);
        let established = UdpSocket::bind(bind_addr).await?;
        established.connect(target).await?;
        let other = UdpSocket::bind(bind_addr).await?;
        other.connect(target).await?;

        let metrics = ctx.metrics_client();
        let before = Self::local_source_rejections(&metrics).await?;
        // Hold both sockets open so only the source port changes. A follow-up
        // echo on the original session distinguishes exhaustion from an outage.
        Self::expect_echo(&established, b"first").await?;
        other.send(b"same-ip-new-session").await?;
        let mut buf = [0u8; 1024];
        match tokio::time::timeout(Duration::from_secs(1), other.recv(&mut buf)).await {
            Err(_) => {}
            Ok(Ok(n)) => anyhow::bail!(
                "Both UDP ports echoed ({n} bytes on the second). Check the IP limit and possible reuse of a live UDP session"
            ),
            Ok(Err(error)) => anyhow::bail!("UDP denial was inconclusive: {error}"),
        }
        Self::expect_echo(&established, b"established").await?;
        let after = Self::local_source_rejections(&metrics).await?;
        anyhow::ensure!(
            checked_counter_delta(before, after)? >= 1.0,
            "No local source rejection was recorded for the missing UDP echo"
        );
        Ok(())
    }

    fn test_allow_localhost_echo() -> TestCase {
        TestCase::new(
            "udp_stream_plugin_allow_localhost",
            "UDPRoute allows the client, limits new sessions per IP and keeps established datagrams flowing",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    match Self::verify_session_rate(&ctx).await {
                        Ok(()) => TestResult::passed_with_message(
                            start.elapsed(),
                            "Only the established UDP session received both echoes".into(),
                        ),
                        Err(error) => TestResult::failed(start.elapsed(), format!("UDP source rate: {error:#}")),
                    }
                })
            },
        )
    }

    /// Deny path: deny-all stream plugin should drop all UDP packets (no echo).
    fn test_deny_all_drops_packet() -> TestCase {
        TestCase::new(
            "udp_stream_plugin_deny_all",
            "UDPRoute stream plugin with deny-all should drop packets (no echo)",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let addr = format!("{}:31393", ctx.target_host);
                    let test_data = b"Hello Deny";

                    match UdpSocket::bind("0.0.0.0:0").await {
                        Ok(socket) => {
                            if let Err(e) = socket.send_to(test_data, &addr).await {
                                return TestResult::failed(start.elapsed(), format!("Send failed: {}", e));
                            }

                            let mut buf = vec![0u8; 1024];
                            match tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf)).await {
                                Ok(Ok((n, _))) => TestResult::failed(
                                    start.elapsed(),
                                    format!("Expected packet drop but received {} bytes — deny-all not working", n),
                                ),
                                Ok(Err(_)) | Err(_) => TestResult::passed_with_message(
                                    start.elapsed(),
                                    "Packet dropped by stream plugin (no echo / timeout) — deny working".to_string(),
                                ),
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Bind failed: {}", e)),
                    }
                })
            },
        )
    }

    /// Short-name annotation: deny UDPRoute uses "udp-deny-all" (no namespace prefix);
    /// namespace is inferred from the UDPRoute's own namespace.
    fn test_short_name_annotation() -> TestCase {
        TestCase::new(
            "udp_stream_plugin_short_name_annotation",
            "Short name annotation (without namespace/) should correctly resolve EdgionStreamPlugins",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let addr = format!("{}:31393", ctx.target_host);

                    match UdpSocket::bind("0.0.0.0:0").await {
                        Ok(socket) => {
                            let _ = socket.send_to(b"ShortName", &addr).await;
                            let mut buf = vec![0u8; 16];
                            match tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf)).await {
                                Ok(Ok((n, _))) => TestResult::failed(
                                    start.elapsed(),
                                    format!(
                                        "Expected denial but received {} bytes — short name annotation may not be resolved",
                                        n
                                    ),
                                ),
                                Ok(Err(_)) | Err(_) => TestResult::passed_with_message(
                                    start.elapsed(),
                                    "Short name annotation resolved correctly — packet denied".to_string(),
                                ),
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Bind failed: {}", e)),
                    }
                })
            },
        )
    }

    /// Fail-close: UDPRoute referencing a non-existent ESP must drop packets rather
    /// than silently forwarding them.
    fn test_missing_esp_fail_close() -> TestCase {
        TestCase::new(
            "udp_stream_plugin_missing_esp_fail_close",
            "UDPRoute referencing a non-existent EdgionStreamPlugins must fail-close (drop packets)",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let addr = format!("{}:31394", ctx.target_host);
                    let test_data = b"Hello FailClose";

                    match UdpSocket::bind("0.0.0.0:0").await {
                        Ok(socket) => {
                            if let Err(e) = socket.send_to(test_data, &addr).await {
                                return TestResult::failed(start.elapsed(), format!("Send failed: {}", e));
                            }

                            let mut buf = vec![0u8; 1024];
                            match tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf)).await {
                                Ok(Ok((n, _))) => TestResult::failed(
                                    start.elapsed(),
                                    format!(
                                        "Expected fail-close (no proxy) but received {} bytes — missing ESP was admitted",
                                        n
                                    ),
                                ),
                                Ok(Err(_)) | Err(_) => TestResult::passed_with_message(
                                    start.elapsed(),
                                    "Packet dropped by gateway — fail-close on missing ESP".to_string(),
                                ),
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Bind failed: {}", e)),
                    }
                })
            },
        )
    }
}

impl TestSuite for UdpStreamPluginsTestSuite {
    fn name(&self) -> &str {
        "UDPRoute StreamPlugins"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![
            Self::test_allow_localhost_echo(),
            Self::test_deny_all_drops_packet(),
            Self::test_short_name_annotation(),
            Self::test_missing_esp_fail_close(),
        ]
    }
}
