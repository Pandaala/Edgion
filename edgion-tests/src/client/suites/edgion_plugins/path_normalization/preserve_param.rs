// Ordinary parameter segments survive the default StripDotAndEmpty policy.
// The EGC pathParameters option controls handling of empty and dot segments.
use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use std::time::Instant;

const HOST: &str = "path-norm-preserve.example.com";

pub struct PathNormalizationPreserveParamTestSuite;

impl PathNormalizationPreserveParamTestSuite {
    // TC-A: plain path (no ;param) through the route → 200
    // Works in both strip and preserve mode.
    fn tc_plain_path_passes() -> TestCase {
        TestCase::new(
            "path_norm_preserve_plain_passes",
            "TC-A: plain /test/preserve/data (no ;param) → PathPrefix /test/preserve → 200",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let url = format!("{}/test/preserve/data", ctx.edgion_plugins_url());
                    match ctx.http_client.get(&url).header("host", HOST).send().await {
                        Ok(r) => {
                            let s = r.status().as_u16();
                            if s == 200 {
                                TestResult::passed_with_message(start.elapsed(), format!("plain path passed: {}", s))
                            } else {
                                TestResult::failed(
                                    start.elapsed(),
                                    format!("expected 200 for plain path, got {} (host: {})", s, HOST),
                                )
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("request failed: {}", e)),
                    }
                })
            },
        )
    }

    // TC-B: ;param in path → PathPrefix /test/preserve still matches → deny "/secret" not hit → 200
    // Strip mode: ;v=1 stripped, path becomes /test/preserve/users/data → prefix match → 200
    // Preserve mode: ;v=1 kept, path is /test/preserve/users;v=1/data → prefix match → 200
    // Both modes return 200.
    fn tc_param_path_200() -> TestCase {
        TestCase::new(
            "path_norm_preserve_param_200",
            "TC-B: /test/preserve/users;v=1/data → route /test/preserve matches (either strip or preserve) → deny /secret not hit → 200",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let url = format!("{}/test/preserve/users;v=1/data", ctx.edgion_plugins_url());
                    match ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST)
                        .send()
                        .await
                    {
                        Ok(r) => {
                            let s = r.status().as_u16();
                            if s == 200 {
                                TestResult::passed_with_message(
                                    start.elapsed(),
                                    format!("/test/preserve/users;v=1/data → 200 (route matched, no deny): {}", s),
                                )
                            } else {
                                TestResult::failed(
                                    start.elapsed(),
                                    format!(
                                        "expected 200 (/test/preserve prefix should match, /secret deny should not fire), got {}",
                                        s
                                    ),
                                )
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("request failed: {}", e)),
                    }
                })
            },
        )
    }

    // TC-D: direct /secret request → Path deny "/secret" fires → 403
    // Both strip and preserve mode: path IS /secret → deny "/secret" matches → 403
    fn tc_direct_secret_denied() -> TestCase {
        TestCase::new(
            "path_norm_preserve_direct_secret_denied",
            "TC-D: direct /secret → Exact /secret route + plugin deny \"/secret\" → 403",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let url = format!("{}/secret", ctx.edgion_plugins_url());
                    match ctx.http_client.get(&url).header("host", HOST).send().await {
                        Ok(r) => {
                            let s = r.status().as_u16();
                            if s == 403 {
                                TestResult::passed_with_message(
                                    start.elapsed(),
                                    format!("direct /secret blocked: {}", s),
                                )
                            } else {
                                TestResult::failed(
                                    start.elapsed(),
                                    format!("expected 403 for direct /secret (deny should fire), got {}", s),
                                )
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("request failed: {}", e)),
                    }
                })
            },
        )
    }
}

impl TestSuite for PathNormalizationPreserveParamTestSuite {
    fn name(&self) -> &str {
        "PathNormalization (ordinary parameter preservation)"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![
            Self::tc_plain_path_passes(),
            Self::tc_param_path_200(),
            Self::tc_direct_secret_denied(),
        ]
    }
}
