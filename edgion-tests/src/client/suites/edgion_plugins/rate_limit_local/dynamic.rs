// RateLimitLocal dynamic hot-reload test suites.
//
// Initial (onKeyMiss=Allow): request without X-Rate-Key → 200
// Invalid (interval=0ms): configuration fails closed → 500
// Update  (onKeyMiss=Deny):  request without X-Rate-Key → 429

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use std::time::Instant;

const HOST: &str = "rate-limit-dynamic.example.com";

async fn do_request_without_key(ctx: &TestContext) -> reqwest::Result<u16> {
    let url = format!("{}/test/rate-limit-dynamic", ctx.http_url());
    ctx.http_client
        .get(&url)
        .header("host", HOST)
        .send()
        .await
        .map(|r| r.status().as_u16())
}

// ============================================================
// Initial: Allow → 200
// ============================================================

pub struct RateLimitLocalDynamicInitialTestSuite;

impl RateLimitLocalDynamicInitialTestSuite {
    fn missing_key_allow_200() -> TestCase {
        TestCase::new(
            "rate_limit_dyn_initial_missing_key_200",
            "[INITIAL] missing X-Rate-Key with onKeyMiss=Allow → 200",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    match do_request_without_key(&ctx).await {
                        Ok(200) => TestResult::passed(start.elapsed()),
                        Ok(s) => TestResult::failed(start.elapsed(), format!("expected 200 got {}", s)),
                        Err(e) => TestResult::failed(start.elapsed(), format!("req err: {}", e)),
                    }
                })
            },
        )
    }
}

#[async_trait::async_trait]
impl TestSuite for RateLimitLocalDynamicInitialTestSuite {
    fn name(&self) -> &str {
        "RateLimitLocal Dynamic - Initial Phase"
    }
    fn test_cases(&self) -> Vec<TestCase> {
        vec![Self::missing_key_allow_200()]
    }
}

pub struct RateLimitLocalDynamicInvalidTestSuite;

impl TestSuite for RateLimitLocalDynamicInvalidTestSuite {
    fn name(&self) -> &str {
        "RateLimitLocal Dynamic - Invalid Interval"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![TestCase::new(
            "rate_limit_dyn_zero_interval_500",
            "A zero interval must fail closed before missing-key bypass",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    match do_request_without_key(&ctx).await {
                        Ok(500) => TestResult::passed(start.elapsed()),
                        Ok(s) => TestResult::failed(start.elapsed(), format!("expected 500 got {s}")),
                        Err(e) => TestResult::failed(start.elapsed(), format!("req err: {e}")),
                    }
                })
            },
        )]
    }
}

// ============================================================
// Update: Deny → 429
// ============================================================

pub struct RateLimitLocalDynamicUpdateTestSuite;

impl RateLimitLocalDynamicUpdateTestSuite {
    fn missing_key_deny_429() -> TestCase {
        TestCase::new(
            "rate_limit_dyn_update_missing_key_429",
            "[UPDATE] missing X-Rate-Key with onKeyMiss=Deny → 429",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    match do_request_without_key(&ctx).await {
                        Ok(429) => TestResult::passed(start.elapsed()),
                        Ok(s) => TestResult::failed(start.elapsed(), format!("expected 429 got {}", s)),
                        Err(e) => TestResult::failed(start.elapsed(), format!("req err: {}", e)),
                    }
                })
            },
        )
    }
}

#[async_trait::async_trait]
impl TestSuite for RateLimitLocalDynamicUpdateTestSuite {
    fn name(&self) -> &str {
        "RateLimitLocal Dynamic - Update Phase"
    }
    fn test_cases(&self) -> Vec<TestCase> {
        vec![Self::missing_key_deny_429()]
    }
}
