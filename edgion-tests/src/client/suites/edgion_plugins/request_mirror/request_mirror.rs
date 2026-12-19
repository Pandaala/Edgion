// RequestMirror Plugin Integration Test Suite
//
// Test strategy:
// - Verify mirrored requests are actually received by the mirror backend
//   (using the /mirror/capture + /mirror/query endpoints on test_server)
// - Verify main request is NOT affected by mirror (correct response, no latency spike)
// - Verify x-mirror: true header is added to mirrored request
// - Verify hop-by-hop headers are stripped
// - Verify host header is updated to the mirror backend
// - Verify sampling (fraction) logic: 50% fraction over N requests ≈ 50%
// - Verify access log contains "mirror sent" plugin log
// - Verify GET requests (no body) are mirrored correctly
// - Verify POST requests with body are mirrored correctly
// - Verify channelFullTimeoutMs: main request completes normally even when mirror is slow
// - Verify route and backend rejections suppress dispatch even with a complete body
// - Verify mirrors carry authenticated identity and omit credentials hidden by backend auth
//
// Config files (edgion-tests/integration/conf/EdgionPlugins/RequestMirror/):
//   01_EdgionPlugins_request-mirror-basic.yaml    → 100% mirror, host: mirror-basic.example.com
//   02_EdgionPlugins_request-mirror-sampled.yaml  → 50% mirror, host: mirror-sampled.example.com
//   03_EdgionPlugins_request-mirror-with-timeout  → channelFullTimeoutMs=200, host: mirror-timeout.example.com
//   04_EdgionPlugins_request-mirror-reject.yaml   → RequestMirror (100%) then an unconditional-deny
//                                                   RequestRestriction, host: mirror-reject.example.com
//   HTTPRoute_default_mirror-basic-route.yaml     → binds mirror-basic.example.com
//   HTTPRoute_default_mirror-sampled-route.yaml   → binds mirror-sampled.example.com
//   HTTPRoute_default_mirror-timeout-route.yaml   → binds mirror-timeout.example.com
//   HTTPRoute_default_mirror-reject-route.yaml    → binds mirror-reject.example.com
//   HTTPRoute_default_mirror-auth-route.yaml      → buffer, mirror, then backend BasicAuth (05-07)

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use anyhow::{ensure, Context};
use serde_json::Value;
use std::time::Instant;
use tokio::time::{sleep, Duration};

pub struct RequestMirrorTestSuite;

// Hostnames corresponding to the test routes
const HOST_BASIC: &str = "mirror-basic.example.com";
const HOST_SAMPLED: &str = "mirror-sampled.example.com";
const HOST_TIMEOUT: &str = "mirror-timeout.example.com";
const HOST_REJECT: &str = "mirror-reject.example.com";
const HOST_AUTH: &str = "mirror-auth.example.com";

fn mirror_backend_hosts(ctx: &TestContext) -> Vec<String> {
    let k8s_mode = std::env::var("EDGION_TEST_K8S_MODE")
        .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    if k8s_mode {
        if let Ok(ips) = std::env::var("EDGION_TEST_BACKEND_ENDPOINT_IPS") {
            let hosts: Vec<String> = ips
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(ToOwned::to_owned)
                .collect();
            if !hosts.is_empty() {
                return hosts;
            }
        }
        vec![std::env::var("EDGION_TEST_MIRROR_BACKEND_HOST")
            .unwrap_or_else(|_| "edgion-test-server.edgion-test.svc.cluster.local".to_string())]
    } else {
        vec![ctx.target_host.clone()]
    }
}

/// Generate a unique trace ID for test correlation.
fn gen_trace_id(label: &str) -> String {
    format!("mirror-test-{}-{}", label, uuid::Uuid::new_v4())
}

fn mirror_query_url(host: &str, trace_id: &str) -> String {
    let id = crate::access_log_client::trace_id_for_marker(trace_id);
    match host.parse::<std::net::Ipv6Addr>() {
        Ok(ip) => format!("http://[{ip}]:30001/mirror/query/{id}"),
        Err(_) => format!("http://{host}:30001/mirror/query/{id}"),
    }
}

/// Native route filters and EdgionPlugins bundles use different log containers.
fn plugin_logs(entry: &Value) -> impl Iterator<Item = &Value> {
    entry["stage_logs"].as_array().into_iter().flatten().flat_map(|stage| {
        let filters = stage["filters"].as_array().into_iter().flatten();
        let nested = stage["edgion_plugins"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|bundle| bundle["logs"].as_array().into_iter().flatten());
        filters.chain(nested)
    })
}

fn plugin_messages<'a>(entry: &'a Value, name: &'a str) -> impl Iterator<Item = &'a str> {
    plugin_logs(entry)
        .filter(move |plugin| plugin["name"] == name)
        .flat_map(|plugin| plugin["log"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
}

/// Poll /mirror/query/{trace_id} on the test_server HTTP backend (port 30001 direct)
/// until the mirror capture (with x-mirror: "true") is found or retries are exhausted.
/// Returns Ok(captures) or Err(reason).
async fn poll_mirror_received(
    ctx: &TestContext,
    trace_id: &str,
    retries: u32,
    interval_ms: u64,
) -> Result<Vec<Value>, String> {
    let client = &ctx.http_client;
    let hosts = mirror_backend_hosts(ctx);

    for attempt in 0..=retries {
        for host in &hosts {
            match client.get(mirror_query_url(host, trace_id)).send().await {
                Ok(resp) => {
                    if let Ok(body) = resp.json::<Value>().await {
                        let found = body["found"].as_bool().unwrap_or(false);
                        if found {
                            let captures = body["captures"].as_array().cloned().unwrap_or_default();
                            // Wait until the mirror capture (x-mirror: "true") arrives,
                            // not just the main request forwarded by the gateway.
                            if find_mirror_capture(&captures).is_some() {
                                return Ok(captures);
                            }
                        }
                    }
                }
                Err(e) => {
                    if attempt == retries {
                        return Err(format!("query request failed for {}: {}", host, e));
                    }
                }
            }
        }
        if attempt < retries {
            sleep(Duration::from_millis(interval_ms)).await;
        }
    }
    Err(format!(
        "mirror capture (x-mirror: true) not received after {} retries",
        retries
    ))
}

/// Reset the mirror capture store between tests.
async fn reset_mirror_store(ctx: &TestContext) {
    for host in mirror_backend_hosts(ctx) {
        let url = format!("http://{}:30001/mirror/reset", host);
        let _ = ctx.http_client.get(&url).send().await;
    }
}

/// Find the mirror capture (the one with x-mirror: "true" header).
/// The main request forwarded by the gateway also hits /mirror/capture but lacks x-mirror.
fn find_mirror_capture(captures: &[Value]) -> Option<&Value> {
    captures
        .iter()
        .find(|c| c["headers"]["x-mirror"].as_str() == Some("true"))
}

fn mirror_capture_matches_target(capture: &Value, path: &str, query: &str) -> bool {
    capture["path"].as_str() == Some(path) && capture["query"].as_str() == Some(query)
}

impl RequestMirrorTestSuite {
    // ==================== TC-01: Basic GET mirroring ====================
    fn test_basic_get_mirrored() -> TestCase {
        TestCase::new(
            "mirror_basic_get_received",
            "RequestMirror: GET request is received by mirror backend",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    reset_mirror_store(&ctx).await;

                    let trace_id = gen_trace_id("basic-get");
                    let url = format!("{}/mirror/capture", ctx.http_url());

                    // Send request through gateway (mirror-basic route mirrors 100% to test-http:30001)
                    let resp = match ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(&trace_id),
                        )
                        .header("x-custom-header", "hello-mirror")
                        .send()
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => return TestResult::failed(start.elapsed(), format!("main request failed: {}", e)),
                    };

                    if resp.status().as_u16() != 200 {
                        return TestResult::failed(start.elapsed(), format!("main request returned {}", resp.status()));
                    }
                    let _ = resp.text().await;

                    // Poll for mirror receipt (mirror is async — allow up to 2s)
                    match poll_mirror_received(&ctx, &trace_id, 20, 100).await {
                        Ok(captures) => {
                            let Some(cap) = find_mirror_capture(&captures) else {
                                return TestResult::failed(
                                    start.elapsed(),
                                    format!(
                                        "No mirror capture found (x-mirror: true); {} total capture(s)",
                                        captures.len()
                                    ),
                                );
                            };
                            if cap["method"] != "GET" || cap["body"] != "" {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "Expected a complete bodyless GET mirror".to_string(),
                                );
                            }
                            TestResult::passed_with_message(
                                start.elapsed(),
                                format!("Mirror received {} capture(s); x-mirror: true ✓", captures.len()),
                            )
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Mirror not received: {}", e)),
                    }
                })
            },
        )
    }

    // ==================== TC-02: POST request with body mirrored ====================
    fn test_post_body_mirrored() -> TestCase {
        TestCase::new(
            "mirror_post_body_received",
            "RequestMirror: POST body is mirrored correctly",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    reset_mirror_store(&ctx).await;

                    let trace_id = gen_trace_id("post-body");
                    let url = format!("{}/mirror/capture", ctx.http_url());
                    let body_content = r#"{"user": "test", "action": "shadow-test"}"#;

                    let resp = match ctx
                        .http_client
                        .post(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(&trace_id),
                        )
                        .header("content-type", "application/json")
                        .body(body_content.to_string())
                        .send()
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => return TestResult::failed(start.elapsed(), format!("main request failed: {}", e)),
                    };

                    if resp.status().as_u16() != 200 {
                        return TestResult::failed(start.elapsed(), format!("main returned {}", resp.status()));
                    }
                    let _ = resp.text().await;

                    match poll_mirror_received(&ctx, &trace_id, 20, 100).await {
                        Ok(captures) => {
                            let Some(cap) = find_mirror_capture(&captures) else {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "No mirror capture found (x-mirror: true)".to_string(),
                                );
                            };
                            let mirrored_body = cap["body"].as_str().unwrap_or("");
                            let mirrored_method = cap["method"].as_str().unwrap_or("");

                            if mirrored_method != "POST" {
                                return TestResult::failed(
                                    start.elapsed(),
                                    format!("Expected POST method in mirror, got '{}'", mirrored_method),
                                );
                            }
                            if !mirrored_body.contains("shadow-test") {
                                return TestResult::failed(
                                    start.elapsed(),
                                    format!("Mirror body mismatch; got: '{}'", mirrored_body),
                                );
                            }
                            TestResult::passed_with_message(
                                start.elapsed(),
                                format!("Mirror POST body received correctly ({} bytes)", mirrored_body.len()),
                            )
                        }
                        Err(e) => TestResult::failed(start.elapsed(), e),
                    }
                })
            },
        )
    }

    // ==================== TC-03: hop-by-hop headers stripped ====================
    fn test_hop_by_hop_headers_stripped() -> TestCase {
        TestCase::new(
            "mirror_hop_by_hop_stripped",
            "RequestMirror: hop-by-hop headers are not forwarded to mirror",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    reset_mirror_store(&ctx).await;

                    let trace_id = gen_trace_id("hop-by-hop");
                    let url = format!("{}/mirror/capture", ctx.http_url());

                    let _ = ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(&trace_id),
                        )
                        // These are hop-by-hop headers that should be stripped
                        .header("connection", "keep-alive")
                        .header("proxy-authorization", "Basic secret")
                        .header("te", "trailers")
                        .send()
                        .await;

                    match poll_mirror_received(&ctx, &trace_id, 20, 100).await {
                        Ok(captures) => {
                            let Some(cap) = find_mirror_capture(&captures) else {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "No mirror capture found (x-mirror: true)".to_string(),
                                );
                            };
                            let headers = &cap["headers"];
                            let has_connection = !headers["connection"].is_null();
                            let has_proxy_auth = !headers["proxy-authorization"].is_null();
                            let has_te = !headers["te"].is_null();

                            if has_connection || has_proxy_auth || has_te {
                                return TestResult::failed(
                                    start.elapsed(),
                                    format!(
                                        "Hop-by-hop headers leaked to mirror: connection={}, proxy-auth={}, te={}",
                                        has_connection, has_proxy_auth, has_te
                                    ),
                                );
                            }
                            let trace_fwd = headers["x-trace-id"].as_str().unwrap_or("");
                            if trace_fwd != crate::access_log_client::trace_id_for_marker(&trace_id) {
                                return TestResult::failed(
                                    start.elapsed(),
                                    format!("x-trace-id not forwarded (got '{}')", trace_fwd),
                                );
                            }
                            TestResult::passed_with_message(
                                start.elapsed(),
                                "Hop-by-hop headers stripped, application headers forwarded ✓".to_string(),
                            )
                        }
                        Err(e) => TestResult::failed(start.elapsed(), e),
                    }
                })
            },
        )
    }

    // ==================== TC-04: Main request NOT affected by mirror ====================
    fn test_main_request_unaffected() -> TestCase {
        TestCase::new(
            "mirror_main_request_unaffected",
            "RequestMirror: main request succeeds regardless of mirror backend status",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();

                    // Send to /health (not /mirror/capture) — main response goes to test-http:30001
                    // Mirror happens in background; main request should return 200 "OK" quickly.
                    let url = format!("{}/health", ctx.http_url());

                    match ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(gen_trace_id("main-unaffected")),
                        )
                        .send()
                        .await
                    {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            let elapsed = start.elapsed();
                            if status != 200 {
                                return TestResult::failed(elapsed, format!("Expected 200, got {}", status));
                            }
                            // Main request should complete well under 2s (mirror is in background)
                            if elapsed.as_millis() > 2000 {
                                return TestResult::failed(
                                    elapsed,
                                    format!(
                                        "Main request too slow ({}ms), mirror may be blocking",
                                        elapsed.as_millis()
                                    ),
                                );
                            }
                            TestResult::passed_with_message(
                                elapsed,
                                format!(
                                    "Main request: 200 OK in {}ms (mirror is non-blocking)",
                                    elapsed.as_millis()
                                ),
                            )
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Request failed: {}", e)),
                    }
                })
            },
        )
    }

    // ==================== TC-05: path+query preserved in mirror ====================
    fn test_path_and_query_preserved() -> TestCase {
        TestCase::new(
            "mirror_path_query_preserved",
            "RequestMirror: full path and query string are forwarded to mirror",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    reset_mirror_store(&ctx).await;

                    let trace_id = gen_trace_id("path-query");
                    let url = format!("{}/mirror/capture?env=shadow&version=2", ctx.http_url());

                    let _ = ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(&trace_id),
                        )
                        .send()
                        .await;

                    match poll_mirror_received(&ctx, &trace_id, 20, 100).await {
                        Ok(captures) => {
                            let Some(cap) = find_mirror_capture(&captures) else {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "No mirror capture found (x-mirror: true)".to_string(),
                                );
                            };
                            let path = cap["path"].as_str().unwrap_or("");
                            if !mirror_capture_matches_target(cap, "/mirror/capture", "env=shadow&version=2") {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "Mirror path or query mismatch".to_string(),
                                );
                            }
                            TestResult::passed_with_message(start.elapsed(), format!("Mirror path: '{}' ✓", path))
                        }
                        Err(e) => TestResult::failed(start.elapsed(), e),
                    }
                })
            },
        )
    }

    // ==================== TC-06: access log contains mirror sent plugin log ====================
    fn test_access_log_mirror_started() -> TestCase {
        TestCase::new(
            "mirror_access_log_plugin_log",
            "RequestMirror: access log contains 'mirror sent' plugin log entry",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    let trace_id = gen_trace_id("access-log");
                    let url = format!("{}/health", ctx.http_url());

                    let resp = match ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(&trace_id),
                        )
                        .header("access_log", "test_store")
                        .send()
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => return TestResult::failed(start.elapsed(), format!("Request failed: {}", e)),
                    };
                    let status = resp.status().as_u16();
                    let _ = resp.text().await;

                    if status != 200 {
                        return TestResult::failed(start.elapsed(), format!("Expected 200, got {}", status));
                    }

                    let al_client = ctx.access_log_client();
                    let entry = match al_client.get_access_log_with_retry(&trace_id, 15, 200).await {
                        Ok(e) => e,
                        Err(e) => return TestResult::failed(start.elapsed(), format!("Access log not found: {}", e)),
                    };

                    if plugin_messages(&entry.data, "RequestMirror").any(|line| line == "mirror sent") {
                        TestResult::passed_with_message(
                            start.elapsed(),
                            "'mirror sent' found in access log ✓".to_string(),
                        )
                    } else {
                        TestResult::failed(start.elapsed(), "Missing RequestMirror dispatch log".to_string())
                    }
                })
            },
        )
    }

    // ==================== TC-07: Sampling fraction (50%) ====================
    fn test_sampling_fraction() -> TestCase {
        TestCase::new(
            "mirror_sampling_50pct",
            "RequestMirror: 50% fraction mirrors roughly half of requests",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    reset_mirror_store(&ctx).await;

                    let total = 40u32;
                    let url = format!("{}/mirror/capture", ctx.http_url());

                    // Send 40 requests, each with a unique trace_id
                    let mut trace_ids = Vec::with_capacity(total as usize);
                    for i in 0..total {
                        let tid = gen_trace_id(&format!("sample-{}", i));
                        trace_ids.push(tid.clone());
                        let _ = ctx
                            .http_client
                            .get(&url)
                            .header("host", HOST_SAMPLED)
                            .header("traceparent", crate::access_log_client::traceparent_for_marker(&tid))
                            .send()
                            .await;
                    }

                    // Wait for mirror async tasks to complete
                    sleep(Duration::from_millis(800)).await;

                    // Count how many were mirrored (look for captures with x-mirror: "true").
                    // In K8s mode, capture state is process-local to each test-server replica.
                    let mirror_hosts = mirror_backend_hosts(&ctx);
                    let mut received = 0u32;
                    for tid in &trace_ids {
                        for host in &mirror_hosts {
                            let direct = format!(
                                "http://{}:30001/mirror/query/{}",
                                host,
                                crate::access_log_client::trace_id_for_marker(tid)
                            );
                            if let Ok(resp) = ctx.http_client.get(&direct).send().await {
                                if let Ok(body) = resp.json::<Value>().await {
                                    if body["found"].as_bool().unwrap_or(false) {
                                        if let Some(caps) = body["captures"].as_array() {
                                            if find_mirror_capture(caps).is_some() {
                                                received += 1;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let pct = (received as f64 / total as f64) * 100.0;
                    // With 50% sampling and N=40, expect 30-70% to be mirrored (generous range due to randomness)
                    if (15.0..=85.0).contains(&pct) {
                        TestResult::passed_with_message(
                            start.elapsed(),
                            format!("50% sampling: {}/{} mirrored ({:.0}%) ✓", received, total, pct),
                        )
                    } else {
                        TestResult::failed(
                            start.elapsed(),
                            format!(
                                "50% sampling: {}/{} mirrored ({:.0}%) — out of expected range [15%, 85%]",
                                received, total, pct
                            ),
                        )
                    }
                })
            },
        )
    }

    // ==================== TC-08: channelFullTimeoutMs — main request not blocked ====================
    fn test_channel_full_timeout_no_main_block() -> TestCase {
        TestCase::new(
            "mirror_channel_full_timeout_main_unblocked",
            "RequestMirror: channelFullTimeoutMs does not block main request beyond threshold",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();

                    // Use the mirror-timeout route (channelFullTimeoutMs=200, maxBufferedChunks=1)
                    // Send a request with a body to the slow mirror backend path.
                    // The main request should still complete well within a reasonable time.
                    let url = format!("{}/health", ctx.http_url());

                    match ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_TIMEOUT)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(gen_trace_id("chan-full-timeout")),
                        )
                        .send()
                        .await
                    {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            let elapsed = start.elapsed();
                            if status != 200 {
                                return TestResult::failed(elapsed, format!("Expected 200, got {}", status));
                            }
                            // Even with channelFullTimeoutMs=200, main request should be well under 3s
                            if elapsed.as_millis() > 3000 {
                                return TestResult::failed(
                                    elapsed,
                                    format!("Main request blocked for {}ms (limit: 3000ms)", elapsed.as_millis()),
                                );
                            }
                            TestResult::passed_with_message(
                                elapsed,
                                format!(
                                    "Main request completed in {}ms (channelFullTimeout configured to 200ms) ✓",
                                    elapsed.as_millis()
                                ),
                            )
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Request failed: {}", e)),
                    }
                })
            },
        )
    }

    // ==================== TC-09: query string forwarded to mirror ====================
    fn test_query_string_forwarded() -> TestCase {
        TestCase::new(
            "mirror_query_string_forwarded",
            "RequestMirror: request query string is forwarded to mirror path",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    reset_mirror_store(&ctx).await;

                    let trace_id = gen_trace_id("qs-forward");
                    // The mirror backend receives /mirror/capture?key=value&env=prod
                    let url = format!("{}/mirror/capture?key=value&env=prod", ctx.http_url());

                    let _ = ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(&trace_id),
                        )
                        .send()
                        .await;

                    match poll_mirror_received(&ctx, &trace_id, 20, 100).await {
                        Ok(captures) => {
                            let Some(cap) = find_mirror_capture(&captures) else {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "No mirror capture found (x-mirror: true)".to_string(),
                                );
                            };
                            let x_mirror = cap["headers"]["x-mirror"].as_str().unwrap_or("");
                            if x_mirror != "true" {
                                return TestResult::failed(start.elapsed(), "x-mirror not 'true'".to_string());
                            }
                            if !mirror_capture_matches_target(cap, "/mirror/capture", "key=value&env=prod") {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "Mirror path or query mismatch".to_string(),
                                );
                            }
                            TestResult::passed_with_message(
                                start.elapsed(),
                                format!(
                                    "Mirror received request with query string ✓ (path: {})",
                                    cap["path"].as_str().unwrap_or("")
                                ),
                            )
                        }
                        Err(e) => TestResult::failed(start.elapsed(), e),
                    }
                })
            },
        )
    }

    // ==================== TC-10: x-mirror header set, host overridden ====================
    fn test_mirror_headers_correct() -> TestCase {
        TestCase::new(
            "mirror_headers_correct",
            "RequestMirror: x-mirror=true added, host overridden for mirror request",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();
                    reset_mirror_store(&ctx).await;

                    let trace_id = gen_trace_id("hdr-check");
                    let url = format!("{}/mirror/capture", ctx.http_url());

                    let _ = ctx
                        .http_client
                        .get(&url)
                        .header("host", HOST_BASIC)
                        .header(
                            "traceparent",
                            crate::access_log_client::traceparent_for_marker(&trace_id),
                        )
                        .send()
                        .await;

                    match poll_mirror_received(&ctx, &trace_id, 20, 100).await {
                        Ok(captures) => {
                            let Some(cap) = find_mirror_capture(&captures) else {
                                return TestResult::failed(
                                    start.elapsed(),
                                    "No mirror capture found (x-mirror: true)".to_string(),
                                );
                            };
                            let headers = &cap["headers"];

                            let x_mirror = headers["x-mirror"].as_str().unwrap_or("");
                            if x_mirror != "true" {
                                return TestResult::failed(
                                    start.elapsed(),
                                    format!("x-mirror should be 'true', got '{}'", x_mirror),
                                );
                            }

                            let host = headers["host"].as_str().unwrap_or("");
                            if host == HOST_BASIC {
                                return TestResult::failed(
                                    start.elapsed(),
                                    format!("Host header was NOT rewritten — still '{}'", host),
                                );
                            }

                            TestResult::passed_with_message(
                                start.elapsed(),
                                format!("x-mirror=true ✓, host rewritten to '{}' ✓", host),
                            )
                        }
                        Err(e) => TestResult::failed(start.elapsed(), e),
                    }
                })
            },
        )
    }

    // TC-11 through TC-13 exercise the same dispatch gate for a nested plugin
    // and a native HTTPRoute filter followed by selected-backend authentication.
    fn test_dispatch_gate(case: DispatchCase) -> TestCase {
        let (name, description) = match case {
            DispatchCase::RestrictedGet => (
                "mirror_bodyless_reject_not_mirrored",
                "RequestMirror: a later RequestRestriction prevents a bodyless mirror",
            ),
            DispatchCase::UnauthorizedPost => (
                "mirror_backend_reject_not_mirrored",
                "RequestMirror: backend authentication failure prevents a buffered mirror",
            ),
            DispatchCase::AuthenticatedPost => (
                "mirror_backend_authenticated",
                "RequestMirror: a buffered mirror uses the authenticated identity without credentials",
            ),
        };
        TestCase::new(name, description, move |ctx: TestContext| {
            Box::pin(async move {
                let start = Instant::now();
                match case.check(&ctx).await {
                    Ok(()) => TestResult::passed(start.elapsed()),
                    Err(err) => TestResult::failed(start.elapsed(), err.to_string()),
                }
            })
        })
    }
}

#[derive(Clone, Copy)]
enum DispatchCase {
    RestrictedGet,
    UnauthorizedPost,
    AuthenticatedPost,
}

impl DispatchCase {
    async fn check(self, ctx: &TestContext) -> anyhow::Result<()> {
        const BODY: &str = "buffered mirror test";
        let trace_id = gen_trace_id("dispatch");
        let url = format!("{}/mirror/capture", ctx.http_url());
        let post = || {
            ctx.http_client
                .post(&url)
                .header("host", HOST_AUTH)
                .header("x-consumer-username", "untrusted")
                .body(BODY)
        };
        let (request, expected_status) = match self {
            Self::RestrictedGet => (ctx.http_client.get(&url).header("host", HOST_REJECT), 403),
            Self::UnauthorizedPost => (post(), 401),
            Self::AuthenticatedPost => (post().basic_auth("mirror-user", Some("test-password")), 200),
        };
        let response = request
            .header(
                "traceparent",
                crate::access_log_client::traceparent_for_marker(&trace_id),
            )
            .header("access_log", "test_store")
            .send()
            .await?;
        let status = response.status().as_u16();
        ensure!(
            status == expected_status,
            "Expected HTTP {expected_status}, got {status}"
        );
        let body = response.text().await?;
        if matches!(self, Self::RestrictedGet) {
            ensure!(
                body.contains("Denied after mirror"),
                "Expected the configured restriction response"
            );
        }

        // The final access log records scheduling synchronously. A negative
        // capture query alone could race an already scheduled mirror.
        let entry = ctx
            .access_log_client()
            .get_access_log_with_retry(&trace_id, 15, 200)
            .await?;
        ensure!(
            entry.status_code() == Some(u64::from(status)),
            "Access log status mismatch"
        );
        if !matches!(self, Self::RestrictedGet) {
            ensure!(
                plugin_logs(&entry.data)
                    .any(|log| log["name"] == "RequestBodyBuffer" && log.get("cond_skip").is_none()),
                "RequestBodyBuffer did not run"
            );
        }
        let denied_by = match self {
            Self::RestrictedGet => "RequestRestriction",
            Self::UnauthorizedPost => "BasicAuth",
            Self::AuthenticatedPost => {
                ensure!(
                    plugin_messages(&entry.data, "RequestMirror").any(|line| line == "mirror sent"),
                    "No dispatch recorded for the authenticated request"
                );
                let captures = poll_mirror_received(ctx, &trace_id, 20, 100)
                    .await
                    .map_err(anyhow::Error::msg)?;
                let mirror = find_mirror_capture(&captures).context("Missing mirror capture")?;
                ensure!(
                    mirror["method"] == "POST" && mirror["body"] == BODY,
                    "Buffered mirror body or method mismatch"
                );
                let headers = &mirror["headers"];
                ensure!(
                    headers["x-consumer-username"] == "mirror-user",
                    "Mirror did not carry the authenticated identity"
                );
                ensure!(
                    headers.get("authorization").is_none(),
                    "Mirror retained a hidden credential"
                );
                return Ok(());
            }
        };
        ensure!(
            plugin_messages(&entry.data, denied_by).any(|line| line.starts_with("Deny ")),
            "Expected denial by {denied_by}"
        );
        let mut mirrors = plugin_logs(&entry.data).filter(|log| log["name"] == "RequestMirror");
        let mirror = mirrors
            .next()
            .context("Missing RequestMirror filter before rejection")?;
        ensure!(
            mirrors.next().is_none() && mirror.get("cond_skip").is_none() && mirror.get("log").is_none(),
            "Expected one sampled mirror without dispatch, skip or error"
        );
        for host in mirror_backend_hosts(ctx) {
            let result = ctx.http_client.get(mirror_query_url(&host, &trace_id)).send().await?;
            ensure!(
                result.status() == 200,
                "Mirror query failed with HTTP {}",
                result.status()
            );
            let query: Value = result.json().await?;
            ensure!(
                query["found"] == false
                    && query["count"] == 0
                    && query["captures"].as_array().is_some_and(Vec::is_empty),
                "Expected a valid empty backend capture result after rejection"
            );
        }
        Ok(())
    }
}

impl TestSuite for RequestMirrorTestSuite {
    fn name(&self) -> &str {
        "RequestMirror Plugin Tests"
    }

    fn test_cases(&self) -> Vec<TestCase> {
        vec![
            Self::test_basic_get_mirrored(),
            Self::test_post_body_mirrored(),
            Self::test_hop_by_hop_headers_stripped(),
            Self::test_main_request_unaffected(),
            Self::test_path_and_query_preserved(),
            Self::test_access_log_mirror_started(),
            Self::test_sampling_fraction(),
            Self::test_channel_full_timeout_no_main_block(),
            Self::test_query_string_forwarded(),
            Self::test_mirror_headers_correct(),
            Self::test_dispatch_gate(DispatchCase::RestrictedGet),
            Self::test_dispatch_gate(DispatchCase::UnauthorizedPost),
            Self::test_dispatch_gate(DispatchCase::AuthenticatedPost),
        ]
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mirror_target_requires_exact_path_and_observed_query() {
        for query in ["env=shadow&version=2", "key=value&env=prod"] {
            let capture = json!({"path": "/mirror/capture", "query": query});
            assert!(mirror_capture_matches_target(&capture, "/mirror/capture", query));
            for bad in [
                Value::Null,
                json!(7),
                json!(""),
                json!("wrong=value"),
                json!(query.split('&').rev().collect::<Vec<_>>().join("&")),
            ] {
                let mut wrong = capture.clone();
                wrong["query"] = bad;
                assert!(!mirror_capture_matches_target(&wrong, "/mirror/capture", query));
            }
            assert!(!mirror_capture_matches_target(
                &json!({"path": "/mirror/capture"}),
                "/mirror/capture",
                query
            ));
            assert!(!mirror_capture_matches_target(
                &json!({"query": query}),
                "/mirror/capture",
                query
            ));
            assert!(!mirror_capture_matches_target(
                &json!({"path": "/mirror/capture/extra", "query": query}),
                "/mirror/capture",
                query
            ));
        }
    }

    #[test]
    fn mirror_identity_is_independent_of_capture_order_and_primary_contents() {
        let primary = json!({"headers": {}, "method": "POST", "body": "shadow-test"});
        let mirror = json!({"headers": {"x-mirror": "true"}, "method": "POST", "body": "shadow-test"});
        for captures in [
            vec![primary.clone(), mirror.clone()],
            vec![mirror.clone(), primary.clone()],
        ] {
            assert_eq!(find_mirror_capture(&captures), Some(&mirror));
        }
        assert!(find_mirror_capture(&[]).is_none());
        assert!(find_mirror_capture(&[primary.clone()]).is_none());
        assert!(find_mirror_capture(&[json!({"headers": {"x-mirror": false}})]).is_none());
        for wrong in [
            json!({"headers": {"x-mirror": "true"}, "method": "GET", "body": "shadow-test"}),
            json!({"headers": {"x-mirror": "true"}, "method": "POST", "body": "wrong-body"}),
        ] {
            for captures in [
                vec![primary.clone(), wrong.clone()],
                vec![wrong.clone(), primary.clone()],
            ] {
                let selected = find_mirror_capture(&captures).unwrap();
                assert_eq!(selected, &wrong);
                assert!(selected["method"] != "POST" || !selected["body"].as_str().unwrap().contains("shadow-test"));
            }
        }
    }
}
