//! Real-Redis coverage for fractional TokenBucket refill state.
//!
//! The test is ignored during ordinary `cargo test` because it requires an
//! isolated Redis fixture. Run it explicitly with:
//!
//! ```text
//! docker compose -f edgion-tests/integration/conf/Services/redis/docker-compose.yaml up -d
//! cargo test -p edgion-tests --test token_bucket_fractional_refill_redis -- --ignored --nocapture
//! ```
//!
//! `EDGION_TEST_REDIS_ENDPOINT` and `EDGION_TEST_REDIS_PASSWORD` may override
//! the fixture defaults. Every scenario uses a unique bucket and
//! removes only that key during cleanup.

use std::{panic::AssertUnwindSafe, time::Duration};

use anyhow::{Context, Result};
use edgion_gateway::link_sys::credential::CredentialState;
use edgion_gateway::link_sys::providers::redis::RedisLinkClient;
use edgion_gateway::plugins::common::redis_rate_limiter::{build_request_quota_key, RateLimitResult, RedisRateLimiter};
use edgion_resources::credentials::materials::BasicAuthMaterial;
use edgion_resources::resources::common::{SecretObjectReference, SecretSlot};
use edgion_resources::resources::edgion_plugins::{RateLimitAlgorithm, RateLimitPolicy};
use edgion_resources::resources::link_sys::redis::{RedisAuth, RedisClientConfig, RedisPool, RedisTimeout};
use futures::FutureExt;

const KEY_PREFIX: &str = "edgion:test:rl:fractional:";
const RATE: u64 = 3;
const WINDOW_MS: i64 = 1_000;
const BASE_MS: i64 = 1_700_000_000_000;

fn redis_config() -> (RedisClientConfig, CredentialState<BasicAuthMaterial>) {
    let endpoint =
        std::env::var("EDGION_TEST_REDIS_ENDPOINT").unwrap_or_else(|_| "redis://127.0.0.1:16379".to_string());
    let password = std::env::var("EDGION_TEST_REDIS_PASSWORD").unwrap_or_else(|_| "edgion-test-pwd".to_string());
    let config = RedisClientConfig {
        endpoints: vec![endpoint],
        auth: Some(RedisAuth {
            slot: SecretSlot {
                secret_ref: SecretObjectReference {
                    group: None,
                    kind: None,
                    name: "integration-redis-credentials".to_string(),
                    namespace: None,
                },
                secret: None,
            },
        }),
        db: Some(0),
        timeout: Some(RedisTimeout {
            connect: Some("3s".to_string()),
            command: Some("2s".to_string()),
        }),
        pool: Some(RedisPool { size: Some(1) }),
        topology: None,
        tls: None,
        tls_verify_hostname: None,
    };
    let auth = CredentialState::Resolved(BasicAuthMaterial {
        username: None,
        password,
    });
    (config, auth)
}

fn redis_key(limit_key: &str) -> String {
    build_request_quota_key(KEY_PREFIX, limit_key)
}

async fn attempt(
    core: &RedisRateLimiter,
    client: &RedisLinkClient,
    limit_key: &str,
    now_ms: i64,
    cost: u32,
) -> Result<RateLimitResult> {
    core.check_at_for_test(
        client,
        &[RateLimitPolicy {
            rate: RATE,
            algorithm: RateLimitAlgorithm::TokenBucket,
            interval: String::new(),
            interval_duration: Some(Duration::from_millis(WINDOW_MS as u64)),
        }],
        KEY_PREFIX,
        cost,
        limit_key,
        now_ms,
    )
    .await
}

async fn fractional_cadence(core: &RedisRateLimiter, client: &RedisLinkClient, limit_key: &str) -> Result<()> {
    let drained = attempt(core, client, limit_key, BASE_MS, 3).await?;
    assert_eq!(
        (drained.allowed, drained.current, drained.remaining, drained.retry_ms),
        (true, 0, 0, 0)
    );

    let denied = attempt(core, client, limit_key, BASE_MS + 500, 2).await?;
    assert_eq!(
        (denied.allowed, denied.current, denied.remaining, denied.retry_ms),
        (false, 1, 0, 167)
    );

    for (offset, expected_balance) in [(1_000, 1), (1_500, 0), (2_000, 0)] {
        let allowed = attempt(core, client, limit_key, BASE_MS + offset, 2).await?;
        assert_eq!(
            (allowed.allowed, allowed.current, allowed.remaining, allowed.retry_ms),
            (true, expected_balance, expected_balance, 0)
        );
    }

    let ttl = client.ttl(&redis_key(limit_key)).await?;
    assert!(
        (1..=2).contains(&ttl),
        "the script must refresh its two-second expiry, got {ttl}"
    );
    Ok(())
}

async fn saturation_clears_credit(core: &RedisRateLimiter, client: &RedisLinkClient, limit_key: &str) -> Result<()> {
    assert_eq!(attempt(core, client, limit_key, BASE_MS, 1).await?.remaining, 2);
    let allowed = attempt(core, client, limit_key, BASE_MS + 500, 1).await?;
    assert_eq!(
        (allowed.allowed, allowed.current, allowed.remaining, allowed.retry_ms),
        (true, 2, 2, 0)
    );
    let denied = attempt(core, client, limit_key, BASE_MS + 667, 3).await?;
    assert_eq!((denied.allowed, denied.current, denied.retry_ms), (false, 2, 167));
    Ok(())
}

async fn clock_rollback_preserves_refill_state(
    core: &RedisRateLimiter,
    client: &RedisLinkClient,
    limit_key: &str,
) -> Result<()> {
    assert_eq!(attempt(core, client, limit_key, BASE_MS, 2).await?.remaining, 1);
    assert_eq!(attempt(core, client, limit_key, BASE_MS + 500, 1).await?.remaining, 1);
    let allowed = attempt(core, client, limit_key, BASE_MS + 250, 1).await?;
    assert_eq!(
        (allowed.allowed, allowed.current, allowed.remaining, allowed.retry_ms),
        (true, 0, 0, 0)
    );
    let denied = attempt(core, client, limit_key, BASE_MS + 500, 1).await?;
    assert_eq!(
        (denied.allowed, denied.current, denied.remaining, denied.retry_ms),
        (false, 0, 0, 167)
    );
    Ok(())
}

async fn run_scenarios(core: &RedisRateLimiter, client: &RedisLinkClient, limit_keys: &[String]) -> Result<()> {
    fractional_cadence(core, client, &limit_keys[0]).await?;
    saturation_clears_credit(core, client, &limit_keys[1]).await?;
    clock_rollback_preserves_refill_state(core, client, &limit_keys[2]).await
}

#[tokio::test]
#[ignore = "requires the integration Redis fixture"]
async fn token_bucket_preserves_fractional_refill_state() -> Result<()> {
    let (config, auth) = redis_config();
    let client = RedisLinkClient::from_test_config("integration/token-bucket-fractional-refill", &config, &auth)?;
    client
        .init_for_test()
        .await
        .context("connect to the integration Redis fixture")?;
    let core = RedisRateLimiter::new();
    let limit_keys = (0..3)
        .map(|_| format!("{{{}}}", uuid::Uuid::new_v4().simple()))
        .collect::<Vec<_>>();

    let outcome = AssertUnwindSafe(run_scenarios(&core, &client, &limit_keys))
        .catch_unwind()
        .await;
    let redis_keys = limit_keys.iter().map(|key| redis_key(key)).collect::<Vec<_>>();
    let key_refs = redis_keys.iter().map(String::as_str).collect::<Vec<_>>();
    let cleanup = client.del(&key_refs).await;
    let shutdown = client.shutdown().await;
    match outcome {
        Ok(result) => result?,
        Err(panic) => std::panic::resume_unwind(panic),
    }
    cleanup?;
    shutdown?;
    Ok(())
}
