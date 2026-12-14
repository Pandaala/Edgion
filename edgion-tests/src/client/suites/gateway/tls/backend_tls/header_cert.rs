//! The shared test server counts retry-sequence calls across all three listeners.
//! A unique ID lets an unguarded control read the next ordinal without resetting
//! another test's counters.

use crate::framework::{TestCase, TestContext, TestResult};
use anyhow::{ensure, Context, Result};
use std::time::{Duration, Instant};

pub(super) fn test_case() -> TestCase {
    TestCase::new(
        "header_cert_backend_mtls",
        "Guard anonymous continuation, retry, keepalive and both mirror orders at the backend boundary",
        |ctx| {
            Box::pin(async move {
                let start = Instant::now();
                match run(&ctx).await {
                    Ok(()) => TestResult::passed(start.elapsed()),
                    Err(error) => TestResult::failed(start.elapsed(), format!("{error:#}")),
                }
            })
        },
    )
    .with_timeout(Duration::from_secs(30))
}

async fn request(ctx: &TestContext, case: &str, path: &str) -> Result<reqwest::Response> {
    Ok(ctx
        .http_client
        .get(format!("{}{path}", ctx.http_url()))
        .header("host", "backend-mtls-guard.example.com")
        .header("x-guard-case", case)
        .timeout(Duration::from_secs(4))
        .send()
        .await?)
}

async fn ordinal(ctx: &TestContext, case: &str, path: &str) -> Result<usize> {
    let response = request(ctx, case, path).await?;
    ensure!(response.status() == 200, "{case} returned {}", response.status());
    let attempt = response
        .headers()
        .get("x-attempt-number")
        .context("missing backend counter")?
        .to_str()?
        .parse()?;
    response.bytes().await?;
    Ok(attempt)
}

async fn run(ctx: &TestContext) -> Result<()> {
    let sequence = || format!("/retry-sequence/{}/200", uuid::Uuid::new_v4());
    for case in ["plaintext", "server-only", "missing-identity"] {
        let path = sequence();
        let response = request(ctx, case, &path).await?;
        ensure!(response.status() == 502, "{case} returned {}", response.status());
        ensure!(ordinal(ctx, "control", &path).await? == 1, "{case} reached the backend");
    }

    let retry = format!("/retry-sequence/{}/503,200", uuid::Uuid::new_v4());
    ensure!(
        ordinal(ctx, "guarded", &retry).await? == 2,
        "mTLS retry did not reach attempt two"
    );
    let mut sockets = std::collections::HashSet::new();
    for _ in 0..12 {
        let body = request(ctx, "guarded", "/echo")
            .await?
            .error_for_status()?
            .text()
            .await?;
        ensure!(body.lines().any(|s| s == "Server: 0.0.0.0:30052"), "wrong mTLS backend");
        let socket = body
            .lines()
            .find_map(|s| s.strip_prefix("Client: "))
            .context("missing client socket")?;
        if !sockets.insert(socket.parse::<std::net::SocketAddr>()?) {
            break;
        }
        ensure!(sockets.len() < 12, "no guarded keepalive connection was reused");
    }

    // Keep sampling all guarded IDs through the asynchronous mirror window.
    // The unguarded route must produce an extra backend call during that time.
    let paths = [sequence(), sequence(), sequence(), sequence()];
    for (case, path) in ["mirror-first", "mirror-last", "mirror-before-backend", "mirror-control"]
        .into_iter()
        .zip(&paths)
    {
        ordinal(ctx, case, path).await?;
    }
    let mut mirrored = false;
    for expected in 2..=21 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        for path in &paths[..3] {
            ensure!(
                ordinal(ctx, "control", path).await? == expected,
                "guarded mirror reached backend"
            );
        }
        mirrored |= ordinal(ctx, "control", &paths[3]).await? > expected;
    }
    ensure!(mirrored, "unguarded mirror never reached backend");
    Ok(())
}
