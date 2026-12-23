//! Exercise one live TCP listener across Gateway ConnectionLimit publications.

use super::ai_backend_cleanup::combine_outcomes;
use crate::dynamic::scenario::{PhaseSuite, Scenario, ScenarioRunFuture};
use crate::dynamic::ScenarioCtx;
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use anyhow::{ensure, Context, Result};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::{sleep, timeout, Instant};

const CONVERGENCE: Duration = Duration::from_secs(15);
const IO_TIMEOUT: Duration = Duration::from_secs(3);

// The shared fixture retires idle TCP relays after two seconds. A silent
// probe reaching that deadline would make a successful admission look denied.
struct Full;

impl TestSuite for Full {
    fn name(&self) -> &str {
        "GatewayConnectionLimitFull"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![TestCase::new(
            "source_limit_full",
            "Close the established socket before the idle deadline",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let probe =
                        crate::suites::gateway::StreamPluginsTestSuite::expect_closed(&ctx.target_host, ctx.tcp_port);
                    match timeout(Duration::from_millis(800), probe).await {
                        Ok(Ok(())) => TestResult::passed_with_message(start.elapsed(), "Connection closed".into()),
                        Ok(Err(error)) => TestResult::failed(start.elapsed(), error),
                        Err(_) => TestResult::failed(start.elapsed(), "No prompt rejection".into()),
                    }
                })
            },
        )]
    }
}

// Keep held sockets active across config publication and Kubernetes phase
// acknowledgements. Dropping the sender on an error also stops the worker.
struct Held {
    stop: tokio::sync::oneshot::Sender<()>,
    worker: tokio::task::JoinHandle<Result<TcpStream>>,
}

impl Held {
    fn new(mut stream: TcpStream) -> Self {
        let (stop, mut done) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut done => return Ok(stream),
                    _ = sleep(Duration::from_millis(300)) => echo(&mut stream).await.context("held relay stopped echoing")?,
                }
            }
        });
        Self { stop, worker }
    }

    async fn close(self) -> Result<()> {
        let _ = self.stop.send(());
        let mut stream = self.worker.await??;
        echo(&mut stream).await.context("held relay closed before release")?;
        close_and_wait(stream).await
    }
}

async fn echo(stream: &mut TcpStream) -> Result<()> {
    const DATA: &[u8] = b"source-cap";
    timeout(IO_TIMEOUT, async {
        stream.write_all(DATA).await?;
        let mut reply = [0; DATA.len()];
        stream.read_exact(&mut reply).await?;
        ensure!(reply == DATA, "incorrect TCP echo");
        Ok(())
    })
    .await
    .context("timed out waiting for TCP echo")?
}

// The admitted socket must survive later phases, so an ordinary transient
// wait_phase echo probe cannot serve as the positive publication barrier.
async fn hold(addr: SocketAddr) -> Result<Held> {
    let deadline = Instant::now() + CONVERGENCE;
    loop {
        let attempt: Result<TcpStream> = async {
            let mut stream = timeout(IO_TIMEOUT, TcpStream::connect(addr)).await??;
            echo(&mut stream).await?;
            Ok(stream)
        }
        .await;
        match attempt {
            Ok(stream) => return Ok(Held::new(stream)),
            Err(error) => {
                let closed = error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                    matches!(
                        e.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof
                    )
                });
                if !closed || Instant::now() >= deadline {
                    return Err(error.context("expected an admitted TCP connection"));
                }
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn second_source(addr: SocketAddr) -> Result<()> {
    // Remote runs (including Kubernetes) have only the client pod's real peer.
    if !addr.is_ipv4() || !addr.ip().is_loopback() {
        return Ok(());
    }
    let socket = TcpSocket::new_v4()?;
    // Local runs may bind another address already assigned to this host
    // without requiring a privileged loopback alias change.
    let override_ip = std::env::var("EDGION_TEST_SECOND_SOURCE_IPV4").ok();
    let ip = override_ip
        .as_deref()
        .unwrap_or("127.0.0.2")
        .parse::<std::net::Ipv4Addr>()?;
    ensure!(
        !ip.is_unspecified() && ip != std::net::Ipv4Addr::LOCALHOST,
        "expected a distinct local source"
    );
    let source = SocketAddr::from((ip, 0));
    if let Err(error) = socket.bind(source) {
        // The targeted macOS StreamPlugins run does not require lo0 aliases.
        if override_ip.is_none() && cfg!(target_os = "macos") && error.kind() == ErrorKind::AddrNotAvailable {
            println!("Second-source probe unavailable: lo0 has no 127.0.0.2 alias");
            return Ok(());
        }
        return Err(error.into());
    }
    let mut stream = timeout(IO_TIMEOUT, socket.connect(addr)).await??;
    echo(&mut stream).await.context("independent source was denied")?;
    println!("Independent source admitted while the first source was capped");
    Ok(())
}

async fn close_and_wait(mut stream: TcpStream) -> Result<()> {
    timeout(IO_TIMEOUT, async {
        stream.shutdown().await?;
        ensure!(stream.read(&mut [0]).await? == 0, "expected EOF after closing relay");
        Ok(())
    })
    .await
    .context("relay did not close before policy change")?
}

async fn hold_two_at_capacity(ctx: &ScenarioCtx, addr: SocketAddr) -> Result<[Held; 2]> {
    let held = [hold(addr).await?, hold(addr).await?];
    ctx.wait_phase(SCENARIO, "full", CONVERGENCE).await?;
    Ok(held)
}

// Three simultaneous echoes from one peer rule out every other policy
// in this fixture, including a source cap left by an interrupted run.
async fn establish_relaxed_limit(ctx: &ScenarioCtx, addr: SocketAddr) -> Result<()> {
    ctx.apply_dir("updates/off.yaml").await?;
    let probes = [hold(addr).await?, hold(addr).await?, hold(addr).await?];
    for probe in probes {
        probe.close().await?;
    }
    Ok(())
}

async fn exercise(ctx: &ScenarioCtx, addr: SocketAddr) -> Result<()> {
    establish_relaxed_limit(ctx, addr).await?;
    ctx.apply_dir("initial").await?;
    let original = hold_two_at_capacity(ctx, addr).await?;

    // The old total of two was full. A third live echo proves that the
    // source-only policy is active and did not retroactively count old sockets.
    ctx.apply_dir("updates/one.yaml").await?;
    let first = hold(addr).await?;
    ctx.assert_phase(SCENARIO, "full").await?;

    // Four live sockets, total limit eight. Only the source limit can close
    // the next socket. Replacing one holder must restore exactly one slot.
    ctx.apply_dir("updates/two.yaml").await?;
    let second = hold(addr).await?;
    ctx.assert_phase(SCENARIO, "full").await?;
    second_source(addr).await?;
    second.close().await?;
    let replacement = hold(addr).await?;
    ctx.assert_phase(SCENARIO, "full").await?;
    // A rejection under the old, still-full cap would not prove a reload.
    replacement.close().await?;

    ctx.apply_dir("updates/one.yaml").await?;
    ctx.wait_phase(SCENARIO, "full", CONVERGENCE).await?;

    // The tracked connection survives a disabled interval. The new socket
    // admitted in that interval never acquires a retroactive slot.
    ctx.apply_dir("updates/off.yaml").await?;
    let untracked = hold(addr).await?;
    ctx.apply_dir("updates/one.yaml").await?;
    ctx.wait_phase(SCENARIO, "full", CONVERGENCE).await?;
    first.close().await?;
    let reused = hold(addr).await?;
    ctx.assert_phase(SCENARIO, "full").await?;
    for stream in original {
        stream.close().await?;
    }
    untracked.close().await?;
    reused.close().await
}

fn run(ctx: ScenarioCtx) -> ScenarioRunFuture {
    Box::pin(async move {
        let addr = ctx.target_socket_addr(ctx.test_ctx.tcp_port).await?;
        let outcome = exercise(&ctx, addr).await;
        // After an error, two.yaml can still pass the same-peer probes.
        // Prove it has been replaced before checking the reset.
        // Always attempt the reset even if this intermediate step fails.
        let recovery = if outcome.is_err() {
            establish_relaxed_limit(&ctx, addr).await
        } else {
            Ok(())
        };
        let restored = async {
            ctx.apply_dir("initial").await?;
            // A delayed one.yaml can arrive between the first two admissions,
            // leaving only the second socket tracked. A fresh pair cannot
            // pass under that policy. Do not reapply between observations.
            let rounds = if outcome.is_err() { 2 } else { 1 };
            for _ in 0..rounds {
                for held in hold_two_at_capacity(&ctx, addr).await? {
                    held.close().await?;
                }
            }
            Ok(())
        }
        .await;
        combine_outcomes([
            ("source limit", outcome),
            ("source limit recovery barrier", recovery),
            ("aggregate restoration", restored),
        ])
    })
}

pub static SCENARIO: &Scenario = &Scenario {
    id: "GatewayConnectionLimitReload",
    conf_path: "Gateway/StreamPlugins/DynamicTest",
    run,
    phases: &[PhaseSuite {
        name: "full",
        factory: || Box::new(Full),
    }],
};
