//! HTTP-01 readiness is checked from the Controller's network before CA activation.
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use edgion_algo::matcher::rfc6125_hostname;
use edgion_common::dns::ResolverSpec;
use edgion_common::egress::{EgressPolicy, EgressResolver};
use edgion_common::link_sys_core::http_client::{build_outbound_client, OutboundClientConfig};
use edgion_resources::resources::edgion_acme::{ActiveHttpChallenge, EdgionAcmeSpec};
use futures::{stream, StreamExt};
use reqwest::{Response, StatusCode, Url};
use tokio::time::{sleep, timeout_at, Instant};

use super::{acme_client::AcmeOperationGuard, http01_wait};

const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_TIMEOUT_MESSAGE: &str =
    "HTTP-01 self-check timed out. Verify Controller DNS, public HTTP port 80 and Gateway challenge routing";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const CHECK_INTERVAL: Duration = Duration::from_secs(2);
const REQUIRED_PASSES: usize = 3;
const MAX_CONCURRENT_PROBES: usize = 8;

/// The authority check can wait for Kubernetes. Check expiry after it returns,
/// including immediately before each individual set_ready call.
pub(super) struct ChallengeGuard<'a> {
    pub attempt: &'a dyn AcmeOperationGuard,
    pub expire_at: u64,
}

#[async_trait::async_trait]
impl AcmeOperationGuard for ChallengeGuard<'_> {
    async fn check(&self, operation: &'static str) -> Result<()> {
        self.attempt.check(operation).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        ensure!(
            now < self.expire_at,
            "HTTP-01 challenge expired before activation; check propagation or shorten the configured wait"
        );
        Ok(())
    }

    async fn cancelled(&self) {
        self.attempt.cancelled().await;
    }
}

pub(super) async fn wait_for_readiness(
    guard: &ChallengeGuard<'_>,
    spec: &EdgionAcmeSpec,
    challenges: &[ActiveHttpChallenge],
) -> Result<()> {
    let delay = http01_wait(&spec.challenge).map_err(anyhow::Error::msg)?;
    let wait = async {
        if let Some(delay) = delay {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            return Ok(());
        }

        let resolver = EgressResolver::new(
            ResolverSpec::System,
            EgressPolicy { block_private: true },
            Duration::ZERO,
        );
        let client = build_outbound_client(OutboundClientConfig {
            total_timeout: Some(REQUEST_TIMEOUT),
            disable_proxy: true,
            // Each pass samples a fresh connection through the load balancer.
            pool_max_idle_per_host: Some(0),
            dns_resolver: Some(Arc::new(resolver)),
            ..Default::default()
        })
        .map_err(|_| anyhow::anyhow!("Cannot initialize HTTP-01 self-check client"))?;

        self_check(guard, &spec.domains, challenges, |url| async {
            // Request errors can contain the token-bearing URL. Never propagate them.
            client.get(url).send().await.ok()
        })
        .await
    };
    tokio::select! {
        biased;
        _ = guard.cancelled() => anyhow::bail!("HTTP-01 readiness wait was cancelled"),
        result = wait => result,
    }
}

fn challenge_url(domains: &[String], challenge: &ActiveHttpChallenge) -> Result<Url> {
    // A CA response cannot introduce a new destination, port or path component.
    let domain = &challenge.domain;
    let token = &challenge.token;
    ensure!(
        domains.iter().any(|requested| requested.eq_ignore_ascii_case(domain))
            && domain.len() <= 253
            && domain.is_ascii()
            && !domain.starts_with('*')
            && rfc6125_hostname::canonical_key(domain).is_some()
            && !token.is_empty()
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && !challenge.key_authorization.is_empty(),
        "Invalid HTTP-01 challenge; verify the requested DNS names and ACME issuer"
    );
    let url = Url::parse(&format!("http://{domain}/.well-known/acme-challenge/{token}"))
        .map_err(|_| anyhow::anyhow!("Invalid HTTP-01 challenge URL"))?;
    // Literal IPs bypass the connector's DNS resolver, including numeric IPv4 spellings.
    ensure!(
        url.domain().is_some_and(|host| host.eq_ignore_ascii_case(domain)),
        "HTTP-01 self-check requires a DNS name"
    );
    Ok(url)
}

async fn self_check<F, Fut>(
    guard: &impl AcmeOperationGuard,
    domains: &[String],
    challenges: &[ActiveHttpChallenge],
    get: F,
) -> Result<()>
where
    F: Fn(Url) -> Fut,
    Fut: Future<Output = Option<Response>>,
{
    let urls = challenges
        .iter()
        .map(|c| challenge_url(domains, c))
        .collect::<Result<Vec<_>>>()?;
    let mut deadline = Instant::now() + CHECK_TIMEOUT;
    let mut passes = 0;
    loop {
        // Transient Lease/source reads retain the order. Only probes and
        // retry intervals consume the shared HTTP budget.
        let checking_authority = Instant::now();
        guard.check("probe HTTP-01 challenges").await?;
        deadline += checking_authority.elapsed();
        let probes = stream::iter(0..urls.len())
            .map(|i| {
                let response = get(urls[i].clone());
                let expected = challenges[i].key_authorization.as_bytes();
                async move {
                    match response.await {
                        Some(response) => matches_response(response, expected).await,
                        None => false,
                    }
                }
            })
            .buffer_unordered(MAX_CONCURRENT_PROBES);
        // Every domain must pass in the same three consecutive rounds.
        let success = timeout_at(deadline, probes.all(std::future::ready))
            .await
            .context(CHECK_TIMEOUT_MESSAGE)?;
        passes = if success { passes + 1 } else { 0 };
        if passes == REQUIRED_PASSES {
            return Ok(());
        }
        timeout_at(deadline, sleep(CHECK_INTERVAL))
            .await
            .context(CHECK_TIMEOUT_MESSAGE)?;
        ensure!(Instant::now() < deadline, CHECK_TIMEOUT_MESSAGE);
    }
}

async fn matches_response(mut response: Response, mut expected: &[u8]) -> bool {
    if response.status() != StatusCode::OK {
        return false;
    }
    // Match in place, rejecting excess bytes even without Content-Length.
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => match expected.strip_prefix(chunk.as_ref()) {
                Some(rest) => expected = rest,
                None => return false,
            },
            Ok(None) => return expected.is_empty(),
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/services/acme/readiness_test.rs"]
mod tests;
