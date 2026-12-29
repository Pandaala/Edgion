//! ResponseCache contracts and bounded shared test-origin observations.

use crate::framework::{test_backend_hosts, TestContext};
use crate::framework::{TestCase, TestResult, TestSuite};
use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::time::Duration;
use std::time::Instant;

pub(crate) const ORIGIN_FIXTURE_HEADER: &str = "x-response-cache-fixture";
const CAPACITY_FIXTURE_ID: &str = "response-cache-capacity";
const FIXTURE_IDS: [&str; 5] = [
    "response-cache-static",
    "response-cache-dynamic",
    "dsl-query-lookup-static",
    "dsl-query-lookup-dynamic",
    CAPACITY_FIXTURE_ID,
];

fn validate_origin_target(id: &str, port: u16) -> Result<()> {
    if !FIXTURE_IDS.contains(&id) || !matches!(port, 30001 | 30002) {
        bail!("invalid origin observation target");
    }
    Ok(())
}

fn observation_url(host: &str, id: &str, port: u16, reset: bool) -> Result<reqwest::Url> {
    validate_origin_target(id, port)?;
    if host.is_empty() {
        bail!("origin observation host is absent");
    }
    let normalized;
    let host = if let Ok(std::net::IpAddr::V6(address)) = host.parse() {
        normalized = format!("[{address}]");
        normalized.as_str()
    } else {
        host
    };
    let mut url = reqwest::Url::parse("http://localhost/response-cache/observations/")?;
    url.set_host(Some(host))
        .map_err(|_| anyhow!("origin observation host is invalid"))?;
    url.set_port(Some(port))
        .map_err(|_| anyhow!("origin observation port is invalid"))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| anyhow!("origin observation URL is invalid"))?;
        path.pop_if_empty().push(id);
        if reset {
            path.push("reset");
        }
    }
    Ok(url)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CountReply {
    count: u64,
}

fn decode_count(bytes: &[u8]) -> Result<u64> {
    if bytes.len() > 256 {
        bail!("origin observation response exceeds its bound");
    }
    let reply: CountReply =
        serde_json::from_slice(bytes).map_err(|_| anyhow!("origin observation reply is invalid"))?;
    Ok(reply.count)
}

async fn observe_one(ctx: &TestContext, host: &str, id: &str, port: u16, reset: bool) -> Result<u64> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let url = observation_url(host, id, port, reset)?;
        let request = if reset {
            ctx.http_client.post(url)
        } else {
            ctx.http_client.get(url)
        };
        let mut response = request.send().await.context("origin observation request failed")?;
        if response.status() != reqwest::StatusCode::OK {
            bail!("origin observation returned an unexpected status");
        }
        let mut types = response.headers().get_all("content-type").iter();
        if types.next().and_then(|value| value.to_str().ok()) != Some("application/json") || types.next().is_some() {
            bail!("origin observation content type is invalid");
        }
        let mut body = Vec::with_capacity(256);
        while let Some(chunk) = response
            .chunk()
            .await
            .context("origin observation response read failed")?
        {
            if body.len().checked_add(chunk.len()).is_none_or(|size| size > 256) {
                bail!("origin observation response exceeds its bound");
            }
            body.extend_from_slice(&chunk);
        }
        decode_count(&body)
    })
    .await
    .map_err(|_| anyhow!("origin observation request timed out"))?
}

fn origin_hosts(ctx: &TestContext) -> Result<Vec<String>> {
    let mut hosts = test_backend_hosts(ctx);
    hosts.sort_unstable();
    hosts.dedup();
    if hosts.is_empty() || hosts.iter().any(String::is_empty) {
        bail!("origin observation hosts are absent");
    }
    Ok(hosts)
}

fn add_count(total: u64, count: u64) -> Result<u64> {
    total
        .checked_add(count)
        .ok_or_else(|| anyhow!("origin observation total overflow"))
}

pub(crate) async fn origin_count(ctx: &TestContext, fixture_id: &str, backend_port: u16) -> Result<u64> {
    origin_counts(ctx, &origin_hosts(ctx)?, fixture_id, backend_port)
        .await?
        .into_iter()
        .try_fold(0, add_count)
}

async fn origin_counts(ctx: &TestContext, hosts: &[String], fixture_id: &str, backend_port: u16) -> Result<Vec<u64>> {
    validate_origin_target(fixture_id, backend_port)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut counts = Vec::with_capacity(hosts.len());
        for host in hosts {
            counts.push(observe_one(ctx, host, fixture_id, backend_port, false).await?);
        }
        Ok(counts)
    })
    .await
    .map_err(|_| anyhow!("origin observation helper timed out"))?
}

pub(crate) async fn reset_origin(ctx: &TestContext, fixture_id: &str, backend_port: u16) -> Result<()> {
    validate_origin_target(fixture_id, backend_port)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        for host in origin_hosts(ctx)? {
            if observe_one(ctx, &host, fixture_id, backend_port, true).await? != 0 {
                bail!("origin reset did not return zero");
            }
        }
        if origin_count(ctx, fixture_id, backend_port).await? != 0 {
            bail!("origin reset did not establish an idle zero observation");
        }
        Ok(())
    })
    .await
    .map_err(|_| anyhow!("origin reset helper timed out"))?
}

/// Negotiated direct-origin evidence. Reqwest text collection cannot observe
/// trailer frames; this probe finishes before the case resets its owned counter.
async fn prove_origin_trailer_wire(ctx: &TestContext, fixture_id: &str, backend_port: u16) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    validate_origin_target(fixture_id, backend_port)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        for host in origin_hosts(ctx)? {
            tokio::time::timeout(Duration::from_secs(3), async {
                let url = observation_url(&host, fixture_id, backend_port, false)?;
                let host = url.host_str().ok_or_else(|| anyhow!("origin trailer host is absent"))?;
                let host = host.trim_start_matches('[').trim_end_matches(']');
                let mut stream = tokio::net::TcpStream::connect((host, backend_port)).await
                    .context("origin trailer connection failed")?;
                let request = format!("GET /cache?variant=trailer HTTP/1.1\r\nHost: cache-fixture.local\r\nTE: trailers\r\nConnection: close, te\r\n{ORIGIN_FIXTURE_HEADER}: {fixture_id}\r\n\r\n");
                stream.write_all(request.as_bytes()).await.context("origin trailer request failed")?;
                let mut wire = Vec::with_capacity(8192);
                let mut chunk = [0u8;1024];
                loop {
                    let size = stream.read(&mut chunk).await.context("origin trailer read failed")?;
                    if size == 0 { break; }
                    if wire.len().checked_add(size).is_none_or(|size| size > 8192) { bail!("origin trailer response exceeds its bound"); }
                    wire.extend_from_slice(&chunk[..size]);
                }
                let text = std::str::from_utf8(&wire).map_err(|_| anyhow!("origin trailer wire is invalid"))?;
                let (head, body) = text.split_once("\r\n\r\n").ok_or_else(|| anyhow!("origin trailer response is truncated"))?;
                if !head.starts_with("HTTP/1.1 200 ") || !head.lines().any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"))
                    || !body.ends_with("0\r\nx-cache-terminal: present\r\n\r\n") {
                    bail!("origin did not emit the negotiated terminal trailer");
                }
                let mut stream = tokio::net::TcpStream::connect((host, backend_port)).await?;
                let request = format!("GET /cache?variant=body-error HTTP/1.1\r\nHost: cache-fixture.local\r\nConnection: close\r\n{ORIGIN_FIXTURE_HEADER}: {fixture_id}\r\n\r\n");
                stream.write_all(request.as_bytes()).await?;
                wire.clear();
                loop {
                    let size = stream.read(&mut chunk).await?;
                    if size == 0 { break; }
                    if wire.len().checked_add(size).is_none_or(|size| size > 8192) { bail!("origin body-error wire exceeds its bound"); }
                    wire.extend_from_slice(&chunk[..size]);
                }
                let wire = std::str::from_utf8(&wire)?;
                let (head, body) = wire.split_once("\r\n\r\n").ok_or_else(|| anyhow!("origin body-error header was not committed"))?;
                if !head.starts_with("HTTP/1.1 200 ") || !body.contains("public incomplete fixture")
                    || body.ends_with("0\r\n\r\n") { bail!("origin body-error fixture did not fail after header/data flush"); }
                Ok::<(), anyhow::Error>(())
            }).await.map_err(|_| anyhow!("origin trailer exchange timed out"))??;
        }
        Ok(())
    }).await.map_err(|_| anyhow!("origin trailer helper timed out"))?
}

pub struct ResponseCacheTestSuite;
pub(crate) struct ResponseCacheDynamicSuite {
    pub phase: &'static str,
}

struct Reply {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
    marker: String,
}

fn append_probe_chunk(bytes: &mut Vec<u8>, chunk: &[u8], id: &str, status: u16) -> Result<()> {
    // Successful capacity objects and dynamic miss receipts fit in 128 bytes.
    // Ordinary error pages retain the existing bounded generic policy.
    let limit = if matches!(id, "response-cache-dynamic" | CAPACITY_FIXTURE_ID) && status == 200 {
        128
    } else {
        1048577 + 4096
    };
    if bytes.len().checked_add(chunk.len()).is_none_or(|size| size > limit) {
        bail!("cache probe response exceeds its bound");
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

async fn probe(
    ctx: &TestContext,
    host: &str,
    id: &str,
    target: &str,
    body: Option<&str>,
    credential: bool,
    extra: Option<(&str, &str)>,
) -> Result<Reply> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let marker = format!("response-cache-{}", uuid::Uuid::new_v4());
        let url = format!("{}{target}", ctx.http_url());
        let mut request = if let Some(body) = body {
            ctx.http_client
                .post(url)
                .header("content-type", "application/json")
                .body(body.to_owned())
        } else {
            ctx.http_client.get(url)
        };
        request = request
            .header("host", host)
            .header(ORIGIN_FIXTURE_HEADER, id)
            .header("traceparent", crate::access_log_client::traceparent_for_marker(&marker));
        // The 512 capacity probes use the origin counter and do not query stored logs.
        if id != CAPACITY_FIXTURE_ID {
            request = request.header("access_log", "test_store");
        }
        if credential {
            request = request.header("x-response-cache-key", "test-response-cache-key");
        }
        if let Some((name, value)) = extra {
            request = request.header(name, value);
        }
        let mut response = request.send().await.context("cache probe failed")?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.context("cache probe body failed")? {
            append_probe_chunk(&mut bytes, &chunk, id, status)?;
        }
        Ok(Reply {
            status,
            headers,
            body: bytes,
            marker,
        })
    })
    .await
    .map_err(|_| anyhow!("cache probe timed out"))?
}

async fn require_origin(ctx: &TestContext, id: &str, port: u16, expected: u64) -> Result<()> {
    let actual = origin_count(ctx, id, port).await?;
    if actual != expected {
        bail!("origin attempt count expected {expected}, received {actual}");
    }
    Ok(())
}

async fn require_hit_log(ctx: &TestContext, reply: &Reply) -> Result<()> {
    let log = ctx
        .access_log_client()
        .get_access_log_with_retry(&reply.marker, 15, 200)
        .await?;
    if log.status_code() != Some(200) || log.upstream_count() != 0 {
        bail!("cache hit did not preserve final status and zero upstream attempts");
    }
    Ok(())
}

async fn require_origin_completion(ctx: &TestContext, reply: &Reply) -> Result<()> {
    let log = ctx
        .access_log_client()
        .get_access_log_with_retry(&reply.marker, 15, 200)
        .await?;
    if log.status_code() != Some(200) || log.upstream_count() != 1 {
        bail!("expected origin response did not complete through the canonical terminal log");
    }
    Ok(())
}

async fn static_contract(ctx: &TestContext) -> Result<()> {
    let id = "response-cache-static";
    let host = "response-cache.example.com";
    prove_origin_trailer_wire(ctx, id, 30001).await?;
    reset_origin(ctx, id, 30001).await?;
    let first = probe(ctx, host, id, "/cache", None, true, None).await?;
    require_origin_completion(ctx, &first).await?;
    let hit = probe(ctx, host, id, "/cache", None, true, None).await?;
    if first.status != 200 || first.body != hit.body || hit.status != 200 || !hit.headers.contains_key("age") {
        bail!("public finite response did not replay with Age");
    }
    require_origin(ctx, id, 30001, 1).await?;
    require_hit_log(ctx, &hit).await?;
    let denied = probe(ctx, host, id, "/cache", None, false, None).await?;
    if denied.status != 401 {
        bail!("authentication denial did not precede cache lookup");
    }
    require_origin(ctx, id, 30001, 1).await?;

    for (index, (target, expected_len)) in [
        ("/cache?variant=empty", Some(0)),
        ("/cache?variant=no-store", None),
        ("/cache?variant=trailer", None),
        ("/cache?variant=empty-trailer", None),
        ("/cache?variant=overflow", Some(1048577)),
        ("/cache?variant=unsupported-vary", None),
        ("/cache?variant=trace-vary", None),
        ("/cache?variant=vary-star", None),
    ]
    .into_iter()
    .enumerate()
    {
        let before = origin_count(ctx, id, 30001).await?;
        let one = probe(ctx, host, id, target, None, true, None).await?;
        require_origin_completion(ctx, &one).await?;
        let two = probe(ctx, host, id, target, None, true, None).await?;
        if one.status != 200
            || two.status != 200
            || one.body != two.body
            || expected_len.is_some_and(|len| one.body.len() != len)
        {
            bail!("finite response variant {index} changed");
        }
        require_origin(ctx, id, 30001, before + if index == 0 { 1 } else { 2 }).await?;
    }
    for color in ["blue", "red"] {
        let before = origin_count(ctx, id, 30001).await?;
        let one = probe(
            ctx,
            host,
            id,
            "/cache?variant=vary",
            None,
            true,
            Some(("x-cache-vary", color)),
        )
        .await?;
        require_origin_completion(ctx, &one).await?;
        let two = probe(
            ctx,
            host,
            id,
            "/cache?variant=vary",
            None,
            true,
            Some(("x-cache-vary", color)),
        )
        .await?;
        if one.body != format!("public cache variation {color}").as_bytes() || two.body != one.body {
            bail!("represented Vary response mixed values");
        }
        require_origin(ctx, id, 30001, before + 1).await?;
    }
    let before = origin_count(ctx, id, 30001).await?;
    for _ in 0..2 {
        if probe(ctx, host, id, "/cache?variant=body-error", None, true, None)
            .await
            .is_ok()
        {
            bail!("origin body failure became a successful complete response");
        }
    }
    require_origin(ctx, id, 30001, before + 2).await?;
    for extra in [
        ("authorization", "Bearer cache-test"),
        ("cookie", "cache_test=yes"),
        ("cache-control", "no-cache"),
    ] {
        let before = origin_count(ctx, id, 30001).await?;
        probe(ctx, host, id, "/cache", None, true, Some(extra)).await?;
        probe(ctx, host, id, "/cache", None, true, Some(extra)).await?;
        require_origin(ctx, id, 30001, before + 2).await?;
    }
    for body in [
        r#"{"query":"query Q($n:Float){ping}","operationName":"Q","variables":{"n":9007199254740993}}"#,
        r#"{"query":"query Q($n:Float){ping}","operationName":"Q","variables":{"n":9007199254740992}}"#,
    ] {
        let before = origin_count(ctx, id, 30001).await?;
        let one = probe(ctx, host, id, "/graphql", Some(body), true, None).await?;
        require_origin_completion(ctx, &one).await?;
        let two = probe(ctx, host, id, "/graphql", Some(body), true, None).await?;
        let value: serde_json::Value = serde_json::from_slice(&one.body)?;
        let digest = format!("{:x}", Sha256::digest(body.as_bytes()));
        if one.status != 200
            || two.status != 200
            || one.body != two.body
            || value["bodySha256"] != digest
            || value["bodyBytes"] != body.len()
            || value["queryCredentialAbsent"] != true
        {
            bail!("raw GraphQL body identity or cache replay changed");
        }
        require_origin(ctx, id, 30001, before + 1).await?;
        require_hit_log(ctx, &two).await?;
    }
    let before = origin_count(ctx, id, 30001).await?;
    let mutation = r#"{"query":"mutation M { update }"}"#;
    probe(ctx, host, id, "/graphql", Some(mutation), true, None).await?;
    probe(ctx, host, id, "/graphql", Some(mutation), true, None).await?;
    require_origin(ctx, id, 30001, before + 2).await?;
    let invalid = probe(ctx, host, id, "/graphql", Some(r#"{"query":"invalid @@"}"#), true, None).await?;
    if invalid.status != 400 {
        bail!("invalid GraphQL envelope did not fail locally");
    }
    require_origin(ctx, id, 30001, before + 2).await?;
    Ok(())
}

async fn capacity_contract(ctx: &TestContext) -> Result<()> {
    use futures::{stream, StreamExt, TryStreamExt};

    let id = CAPACITY_FIXTURE_ID;
    let host = "response-cache.example.com";
    // A repeated invocation must establish its own 256 misses even on a warm Gateway.
    let batch = uuid::Uuid::new_v4().to_string();
    let before = origin_count(ctx, id, 30001).await?;
    let after_warmup = add_count(before, 256)?;
    for replay in [false, true] {
        stream::iter(0..=u8::MAX)
            .map(Ok)
            .try_for_each_concurrent(8, |object| {
                let batch = &batch;
                async move {
                    let target = format!("/cache?variant=capacity-{object}");
                    let reply = probe(ctx, host, id, &target, None, true, Some(("x-cache-vary", batch))).await?;
                    if reply.status != 200
                        || reply.body != format!("public cache object {object}").as_bytes()
                        || reply.headers.contains_key("age") != replay
                    {
                        bail!("capacity object {object} returned an unexpected response (replay={replay})");
                    }
                    Ok(())
                }
            })
            .await?;
        require_origin(ctx, id, 30001, after_warmup).await?;
    }
    Ok(())
}

impl TestSuite for ResponseCacheTestSuite {
    fn name(&self) -> &str {
        "ResponseCache Tests"
    }
    fn test_cases(&self) -> Vec<TestCase> {
        vec![
            TestCase::new(
                "response_cache_static_contract",
                "Sequential public origin, denial, raw GraphQL and bounded bypass contract",
                |ctx| {
                    Box::pin(async move {
                        let start = Instant::now();
                        match static_contract(&ctx).await {
                            Ok(()) => TestResult::passed(start.elapsed()),
                            Err(error) => TestResult::failed(start.elapsed(), error.to_string()),
                        }
                    })
                },
            ),
            TestCase::new(
                "response_cache_process_capacity",
                "256 distinct small responses survive a complete warmup and replay without additional origin attempts",
                |ctx| {
                    Box::pin(async move {
                        let start = Instant::now();
                        match capacity_contract(&ctx).await {
                            Ok(()) => TestResult::passed(start.elapsed()),
                            Err(error) => TestResult::failed(start.elapsed(), error.to_string()),
                        }
                    })
                },
            )
            // Both passes must finish within the origin and route's 60-second lifetime.
            .with_timeout(Duration::from_secs(45)),
        ]
    }
}

fn dynamic_ordinal(body: &[u8], port: u16) -> Result<u64> {
    if body.len() > 128 {
        bail!("dynamic origin body exceeds its bound");
    }
    let text = std::str::from_utf8(body).map_err(|_| anyhow!("dynamic origin body is invalid"))?;
    let prefix = format!("public cache fixture backend {port} origin ");
    let decimal = text
        .strip_prefix(&prefix)
        .ok_or_else(|| anyhow!("dynamic backend target did not converge"))?;
    if decimal.is_empty() || decimal.len() > 20 || !decimal.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("dynamic origin ordinal is invalid");
    }
    let ordinal = decimal
        .parse::<u64>()
        .map_err(|_| anyhow!("dynamic origin ordinal is invalid"))?;
    if ordinal == 0 || decimal != ordinal.to_string() {
        bail!("dynamic origin ordinal is invalid");
    }
    Ok(ordinal)
}

struct DynamicActivity {
    before: Vec<u64>,
    after: Vec<u64>,
    upstreams: usize,
    age: bool,
}

#[derive(Default)]
struct DynamicMissReceipt {
    origin: Option<(Vec<u64>, Vec<u8>)>,
}
impl DynamicMissReceipt {
    fn pending_publication(
        &self,
        phase: &str,
        reply: &Reply,
        log: &crate::access_log_client::AccessLogEntry,
        before: &[u64],
        after: &[u64],
    ) -> bool {
        if self.origin.is_some() || before != after || log.status_code() != Some(u64::from(reply.status)) {
            return false;
        }
        match (phase, reply.status) {
            ("target", 503) => log.has_diagnostic("error", "BackendEndpointSliceNotFoundByRoundRobinDefault"),
            ("public-get", 401) => {
                let stage = &log.data["stage_logs"][0];
                let owner = &stage["edgion_plugins"][0];
                let plugin = &owner["logs"][0];
                reply.body == b"401 Unauthorized - Missing API key"
                    && log.route_name() == Some("response-cache-dynamic")
                    && log.data.get("backend_context").is_some_and(serde_json::Value::is_null)
                    && stage["stage"] == "request_filters"
                    && owner["name"] == "response-cache-dynamic"
                    && plugin["name"] == "KeyAuth"
                    && plugin["log"][0] == "Deny no key"
            }
            _ => false,
        }
    }

    fn observe(&mut self, cached: bool, body: &[u8], port: u16, activity: DynamicActivity) -> Result<bool> {
        let DynamicActivity {
            before,
            after,
            upstreams,
            age,
        } = activity;
        let ordinal = dynamic_ordinal(body, port)?;
        match upstreams {
            1 => {
                // The response ordinal belongs to the one replica that served the miss.
                let mut changed = before.iter().zip(&after).filter(|(a, b)| a != b);
                if before.len() != after.len()
                    || !matches!(changed.next(), Some((&old, &new)) if old.checked_add(1) == Some(new) && new == ordinal)
                    || changed.next().is_some()
                {
                    bail!("dynamic origin ordinal and attempt count disagree");
                }
                let bypassed = !cached && self.origin.as_ref().is_some_and(|(last, _)| *last == before);
                self.origin = Some((after, body.to_vec()));
                Ok(bypassed)
            }
            0 if after == before => {
                if !cached {
                    self.origin = None;
                    return Ok(false);
                }
                Ok(age
                    && self
                        .origin
                        .as_ref()
                        .is_some_and(|(last, previous)| *last == after && previous == body))
            }
            _ => bail!("dynamic response and actual origin activity disagree"),
        }
    }
}

fn dynamic_profile_matches(controller: &serde_json::Value, gateway: &serde_json::Value, phase: &str) -> bool {
    let matches = |resource: &serde_json::Value| {
        let cache = resource["spec"]["requestPlugins"]
            .as_array()
            .and_then(|entries| entries.iter().find(|entry| entry["type"] == "ResponseCache"));
        let cache_ok = cache.is_some_and(|entry| {
            let public_get = matches!(phase, "public-get" | "detached");
            entry["enable"].as_bool().unwrap_or(true) == (phase != "disabled")
                && entry["config"]["maxTtl"] == "60s"
                && entry["config"]["graphqlQueries"].as_bool().unwrap_or(false) != public_get
                && entry["config"]["sharePublicGet"].as_bool().unwrap_or(false) == public_get
        });
        let body = resource["spec"]["responseBodyPlugins"].as_array();
        let body_ok = if phase == "body-filter" {
            body.is_some_and(|entries| {
                entries.len() == 1 && entries[0]["type"] == "BandwidthLimit" && entries[0]["config"]["rate"] == "100mb"
            })
        } else {
            body.is_none_or(Vec::is_empty)
        };
        cache_ok && body_ok
    };
    matches(controller) && matches(gateway) && same_publication(controller, gateway)
}

fn same_publication(controller: &serde_json::Value, gateway: &serde_json::Value) -> bool {
    controller["metadata"]["resourceVersion"]
        .as_str()
        .is_some_and(|version| !version.is_empty())
        && controller["metadata"]["resourceVersion"] == gateway["metadata"]["resourceVersion"]
        && controller["metadata"].get("generation") == gateway["metadata"].get("generation")
        && controller["metadata"].get("uid") == gateway["metadata"].get("uid")
}

async fn dynamic_resource_ready(
    ctx: &TestContext,
    matches: impl FnOnce(&serde_json::Value, &serde_json::Value) -> bool,
) -> Result<bool> {
    let controller = crate::suites::status::helpers::fetch_resource_status(
        ctx,
        "EdgionPlugins",
        "edgion-default",
        "response-cache-dynamic",
    )
    .await
    .map_err(|error| anyhow!(error))?;
    let accepted = crate::suites::status::helpers::controller_local_conditions(&controller["status"])
        .and_then(|conditions| conditions.iter().find(|condition| condition["type"] == "Accepted"));
    if !accepted.is_some_and(|condition| {
        condition["status"] == "True"
            && controller["metadata"]["generation"]
                .as_i64()
                .is_none_or(|generation| condition["observedGeneration"].as_i64() == Some(generation))
    }) {
        return Ok(false);
    }
    let base =
        std::env::var("EDGION_TEST_GATEWAY_ADMIN_URL").unwrap_or_else(|_| format!("http://{}:12001", ctx.target_host));
    let mut request = ctx
        .http_client
        .get(format!("{}/configclient/EdgionPlugins", base.trim_end_matches('/')))
        .query(&[("namespace", "edgion-default"), ("name", "response-cache-dynamic")])
        .timeout(Duration::from_secs(3));
    if let Ok(token) = std::env::var("EDGION_GATEWAY_ADMIN_TOKEN") {
        request = request.bearer_auth(token);
    }
    let mut response = request
        .send()
        .await
        .context("dynamic Gateway profile request failed")?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().checked_add(chunk.len()).is_none_or(|size| size > 65536) {
            bail!("dynamic Gateway profile exceeds its bound");
        }
        bytes.extend_from_slice(&chunk);
    }
    let gateway: serde_json::Value = serde_json::from_slice(&bytes)?;
    Ok(gateway["success"] == true && matches(&controller, &gateway["data"]))
}

pub(crate) async fn verify_response_keys(ctx: &crate::dynamic::ScenarioCtx) -> Result<()> {
    use crate::dynamic::apply::{apply_yaml_documents, build_client};
    use serde_json::{json, Value};

    let path = ctx.resolve("updates/disable/10_EdgionPlugins.yaml");
    let base: Value = edgion_resources::yaml::from_str(&tokio::fs::read_to_string(&path).await?)?;
    let client = build_client(&ctx.controller_url)?;
    for (index, (header, rate, script)) in [
        (Some("one"), Some("100mb"), Some("first")),
        (Some("two"), Some("100mb"), Some("first")),
        (Some("two"), Some("50mb"), Some("first")),
        (Some("two"), Some("50mb"), Some("second")),
        (None, Some("50mb"), Some("second")),
        (None, None, Some("second")),
        (None, None, None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut resource = base.clone();
        let spec = &mut resource["spec"];
        if let Some(value) = header {
            spec["responseHeaderPlugins"] = json!([{"type":"ResponseHeaderModifier",
                "config":{"set":[{"name":"x-sync-stage","value":value}]}}]);
        }
        if let Some(rate) = rate {
            spec["responseBodyPlugins"] = json!([{"type":"BandwidthLimit","config":{"rate":rate}}]);
        }
        if let Some(value) = script {
            spec["asyncResponsePlugins"] = json!([{"type":"Dsl","config":{
                "name":value, "source":format!("resp.set_header(\"x-async-stage\", \"{value}\")")
            }}]);
        }
        apply_yaml_documents(&client, &path, &serde_saphyr::to_string(&resource)?).await?;
        let published = |observed: &Value| {
            ["responseHeaderPlugins", "responseBodyPlugins", "asyncResponsePlugins"]
                .iter()
                .all(|&key| {
                    let expected = &resource["spec"][key];
                    let actual = &observed["spec"][key];
                    if expected.is_null() {
                        return actual.is_null();
                    }
                    actual.as_array().is_some_and(|entries| entries.len() == 1)
                        && actual[0]["type"] == expected[0]["type"]
                        && expected[0]["config"].as_object().is_some_and(|fields| {
                            fields.iter().all(|(field, value)| actual[0]["config"][field] == *value)
                        })
                })
        };
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if dynamic_resource_ready(&ctx.test_ctx, |a, b| {
                    same_publication(a, b) && published(a) && published(b)
                })
                .await?
                {
                    let reply = probe(
                        &ctx.test_ctx,
                        "response-cache-dynamic.example.com",
                        "response-cache-dynamic",
                        "/cache?dynamic=response-keys",
                        None,
                        true,
                        None,
                    )
                    .await?;
                    if reply.status == 200
                        && reply.headers.get("x-sync-stage").map(|v| v.as_bytes()) == header.map(str::as_bytes)
                        && reply.headers.get("x-async-stage").map(|v| v.as_bytes()) == script.map(str::as_bytes)
                    {
                        return Ok::<_, anyhow::Error>(());
                    }
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .with_context(|| format!("response key transition {index} did not converge"))??;
    }
    Ok(())
}

async fn dynamic_contract(ctx: &TestContext, phase: &str) -> Result<()> {
    let id = "response-cache-dynamic";
    let host = "response-cache-dynamic.example.com";
    let target = "/cache?dynamic=publication-contract";
    if phase == "deleted" {
        let before = origin_count(ctx, id, 30002).await?;
        let reply = probe(ctx, host, id, target, None, true, None).await?;
        if reply.status != 404 {
            bail!("deleted route remains reachable");
        }
        return require_origin(ctx, id, 30002, before).await;
    }
    let public_get = matches!(phase, "public-get" | "detached");
    let cached = !matches!(phase, "disabled" | "body-filter" | "detached");
    let port = if phase == "target" || public_get { 30002 } else { 30001 };
    // Every invocation is one transition: the two reenabled transitions never share this owner.
    let mut receipt = DynamicMissReceipt::default();
    let hosts = origin_hosts(ctx)?;
    loop {
        if !dynamic_resource_ready(ctx, |a, b| dynamic_profile_matches(a, b, phase)).await? {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        let before = origin_counts(ctx, &hosts, id, port).await?;
        // Every miss advances the next client address. A cache keyed by XFF can
        // never pass the cross-client check by warming both sides of a pair.
        let total = before.iter().copied().try_fold(0, add_count)?;
        let address = std::net::Ipv6Addr::from((0x2001_0db8_u128 << 96) | u128::from(total)).to_string();
        let extra = public_get.then_some(("x-forwarded-for", address.as_str()));
        let reply = probe(ctx, host, id, target, None, !public_get, extra).await?;
        let log = ctx
            .access_log_client()
            .get_access_log_with_retry(&reply.marker, 15, 200)
            .await?;
        let after = origin_counts(ctx, &hosts, id, port).await?;
        // EndpointSlice and route-runtime publication can trail the raw resource view.
        if receipt.pending_publication(phase, &reply, &log, &before, &after) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        if reply.status != 200 || log.status_code() != Some(200) {
            bail!("dynamic origin status did not converge");
        }
        // A predecessor origin may still use the old target while the mapping is received.
        if dynamic_ordinal(&reply.body, port).is_err() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        if receipt.observe(
            cached,
            &reply.body,
            port,
            DynamicActivity {
                before,
                after,
                upstreams: log.upstream_count(),
                age: reply.headers.contains_key("age"),
            },
        )? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

impl TestSuite for ResponseCacheDynamicSuite {
    fn name(&self) -> &str {
        "ResponseCache dynamic phase"
    }
    fn test_cases(&self) -> Vec<TestCase> {
        let phase = self.phase;
        vec![TestCase::new(
            format!("response_cache_dynamic_{phase}"),
            "Accepted publication and independent origin attempts",
            move |ctx| {
                Box::pin(async move {
                    let start = Instant::now();
                    let result = tokio::time::timeout(Duration::from_secs(20), dynamic_contract(&ctx, phase))
                        .await
                        .map_err(|_| anyhow!("dynamic phase miss-to-hit convergence timed out"))
                        .and_then(|result| result);
                    match result {
                        Ok(()) => TestResult::passed(start.elapsed()),
                        Err(error) => TestResult::failed(start.elapsed(), error.to_string()),
                    }
                })
            },
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn target_endpoint_convergence_requires_exact_failure_before_a_new_origin_receipt() {
        let reply = |status| Reply {
            status,
            headers: Default::default(),
            body: Vec::new(),
            marker: String::new(),
        };
        let log = |status, kind: &str, code: &str| crate::access_log_client::AccessLogEntry {
            data: serde_json::json!({
                "request_info": {"status": status},
                "diagnostics": [{"kind": kind, "code": code}],
            }),
        };
        let code = "BackendEndpointSliceNotFoundByRoundRobinDefault";
        let missing = log(503, "error", code);
        let mut receipt = DynamicMissReceipt::default();
        assert!(receipt.pending_publication("target", &reply(503), &missing, &[4], &[4]));
        assert!(receipt.origin.is_none());
        for phase in ["initial", "disabled", "reenabled", "body-filter", "deleted"] {
            assert!(!receipt.pending_publication(phase, &reply(503), &missing, &[4], &[4]));
        }
        for status in [200, 404, 500, 502, 504] {
            assert!(!receipt.pending_publication("target", &reply(status), &missing, &[4], &[4]));
            assert!(!receipt.pending_publication("target", &reply(503), &log(status, "error", code), &[4], &[4]));
        }
        assert!(!receipt.pending_publication("target", &reply(503), &log(503, "info", code), &[4], &[4]));
        assert!(!receipt.pending_publication("target", &reply(503), &log(503, "error", "InternalError"), &[4], &[4]));
        let absent = crate::access_log_client::AccessLogEntry {
            data: serde_json::json!({"request_info": {"status": 503}}),
        };
        assert!(!receipt.pending_publication("target", &reply(503), &absent, &[4], &[4]));
        assert!(!receipt.pending_publication("target", &reply(503), &missing, &[4], &[5]));
        assert!(!receipt.pending_publication("target", &reply(503), &missing, &[4], &[3]));

        let body = |ordinal| format!("public cache fixture backend 30002 origin {ordinal}").into_bytes();
        let activity = |before, after, upstreams, age| DynamicActivity {
            before: vec![before],
            after: vec![after],
            upstreams,
            age,
        };
        // A transient response and a pre-existing hit cannot prove a new target miss.
        assert!(!receipt.observe(true, &body(4), 30002, activity(4, 4, 0, true)).unwrap());
        assert!(receipt.pending_publication("target", &reply(503), &missing, &[4], &[4]));
        assert!(!receipt
            .observe(true, &body(5), 30002, activity(4, 5, 1, false))
            .unwrap());
        // After the actual target miss, another 503 must fail the status assertion.
        assert!(!receipt.pending_publication("target", &reply(503), &missing, &[5], &[5]));
        assert!(!receipt.observe(true, &body(4), 30002, activity(5, 5, 0, true)).unwrap());
        assert!(!receipt
            .observe(true, &body(5), 30002, activity(5, 5, 0, false))
            .unwrap());
        assert!(receipt.observe(true, &body(5), 30002, activity(5, 5, 0, true)).unwrap());
    }

    #[test]
    fn public_get_convergence_only_retries_the_predecessor_key_auth_before_a_new_miss() {
        let mut receipt = DynamicMissReceipt::default();
        let mut reply = Reply {
            status: 401,
            headers: Default::default(),
            body: b"401 Unauthorized - Missing API key".to_vec(),
            marker: String::new(),
        };
        let log = crate::access_log_client::AccessLogEntry {
            data: serde_json::json!({
                "request_info": {"status": 401},
                "match_info": [{"rsc": {"name": "response-cache-dynamic"}}],
                "backend_context": null,
                "stage_logs": [{"stage": "request_filters", "edgion_plugins": [{
                    "name": "response-cache-dynamic", "logs": [{"name": "KeyAuth", "log": ["Deny no key"]}]
                }]}]
            }),
        };
        assert!(receipt.pending_publication("public-get", &reply, &log, &[3], &[3]));
        assert!(!receipt.pending_publication("detached", &reply, &log, &[3], &[3]));
        assert!(!receipt.pending_publication("public-get", &reply, &log, &[3], &[4]));
        for (pointer, replacement) in [
            ("/request_info/status", serde_json::json!(403)),
            ("/match_info/0/rsc/name", serde_json::json!("another-route")),
            ("/backend_context", serde_json::json!({"upstreams": [{}]})),
            (
                "/stage_logs/0/edgion_plugins/0/name",
                serde_json::json!("another-policy"),
            ),
            (
                "/stage_logs/0/edgion_plugins/0/logs/0/name",
                serde_json::json!("AnotherPlugin"),
            ),
            (
                "/stage_logs/0/edgion_plugins/0/logs/0/log/0",
                serde_json::json!("Deny bad key"),
            ),
        ] {
            let mut different = log.clone();
            *different.data.pointer_mut(pointer).unwrap() = replacement;
            assert!(
                !receipt.pending_publication("public-get", &reply, &different, &[3], &[3]),
                "{pointer}"
            );
        }
        reply.body.clear();
        assert!(!receipt.pending_publication("public-get", &reply, &log, &[3], &[3]));
        reply.body = b"401 Unauthorized - Missing API key".to_vec();
        receipt.origin = Some((vec![3], Vec::new()));
        assert!(!receipt.pending_publication("public-get", &reply, &log, &[3], &[3]));
    }

    #[test]
    fn dynamic_probe_caps_successful_receipts_and_preserves_bounded_ordinary_error_pages() {
        let id = "response-cache-dynamic";
        let mut success = Vec::new();
        append_probe_chunk(&mut success, &[b'x'; 64], id, 200).unwrap();
        append_probe_chunk(&mut success, &[b'y'; 64], id, 200).unwrap();
        assert_eq!(success.len(), 128);
        assert!(append_probe_chunk(&mut success, b"z", id, 200).is_err());
        assert_eq!(success.len(), 128, "overflow chunk is never copied");
        let mut error = Vec::new();
        append_probe_chunk(&mut error, &[b'x'; 100], id, 404).unwrap();
        append_probe_chunk(&mut error, &[b'y'; 100], id, 404).unwrap();
        assert_eq!(error.len(), 200, "ordinary 404 pages may exceed the finite receipt cap");
        let remaining = vec![b'z'; 1048577 + 4096 - error.len()];
        append_probe_chunk(&mut error, &remaining, id, 404).unwrap();
        assert!(append_probe_chunk(&mut error, b"z", id, 404).is_err());
        assert_eq!(error.len(), 1048577 + 4096);
        let mut one_chunk = Vec::new();
        assert!(append_probe_chunk(&mut one_chunk, &[b'x'; 129], id, 200).is_err());
        assert!(one_chunk.is_empty());
    }

    #[test]
    fn dynamic_receipt_tracks_replica_local_ordinals_and_unchanged_hits() {
        let mut receipt = DynamicMissReceipt::default();
        let body = b"public cache fixture backend 30001 origin 1";
        let activity = |before: &[u64], after: &[u64], upstreams| DynamicActivity {
            before: before.to_vec(),
            after: after.to_vec(),
            upstreams,
            age: upstreams == 0,
        };
        let first = &[1, 1, 0];
        let next = &[1, 1, 1];
        assert!(!receipt.observe(true, body, 30001, activity(first, next, 1)).unwrap());
        assert!(receipt.observe(true, body, 30001, activity(next, next, 0)).unwrap());
        let shifted = &[0, 2, 1];
        assert!(!receipt
            .observe(true, body, 30001, activity(shifted, shifted, 0))
            .unwrap());
        assert!(receipt.observe(true, body, 30001, activity(next, shifted, 0)).is_err());
        for invalid in [&[2, 1, 0], &[0, 2, 1], &[1, 1, 2], &[1, 1, 0]] {
            assert!(receipt.observe(true, body, 30001, activity(first, invalid, 1)).is_err());
        }
        let mut bypass = DynamicMissReceipt::default();
        assert!(!bypass
            .observe(false, body, 30001, activity(&[0, 0], &[1, 0], 1))
            .unwrap());
        assert!(bypass
            .observe(false, body, 30001, activity(&[1, 0], &[1, 1], 1))
            .unwrap());
    }

    #[test]
    fn dynamic_miss_receipt_requires_a_new_ordinal_and_resets_per_transition() {
        let body = |ordinal| format!("public cache fixture backend 30001 origin {ordinal}").into_bytes();
        let activity = |before, after, upstreams, age| DynamicActivity {
            before: vec![before],
            after: vec![after],
            upstreams,
            age,
        };
        let mut receipt = DynamicMissReceipt::default();
        assert!(!receipt.observe(true, &body(1), 30001, activity(1, 1, 0, true)).unwrap());
        assert!(!receipt
            .observe(true, &body(2), 30001, activity(1, 2, 1, false))
            .unwrap());
        assert!(!receipt
            .observe(true, &body(3), 30001, activity(2, 3, 1, false))
            .unwrap());
        assert!(!receipt.observe(true, &body(1), 30001, activity(3, 3, 0, true)).unwrap());
        assert!(receipt.observe(true, &body(3), 30001, activity(3, 3, 0, true)).unwrap());
        let mut restored = DynamicMissReceipt::default();
        assert!(!restored
            .observe(true, &body(3), 30001, activity(3, 3, 0, true))
            .unwrap());
        assert!(!restored
            .observe(true, &body(4), 30001, activity(3, 4, 1, false))
            .unwrap());
        assert!(restored
            .observe(true, &body(4), 30001, activity(4, 4, 0, true))
            .unwrap());
        let mut bypass = DynamicMissReceipt::default();
        assert!(!bypass
            .observe(false, &body(5), 30001, activity(4, 5, 1, false))
            .unwrap());
        assert!(!bypass.observe(false, &body(5), 30001, activity(5, 5, 0, true)).unwrap());
        assert!(!bypass
            .observe(false, &body(6), 30001, activity(5, 6, 1, false))
            .unwrap());
        assert!(bypass
            .observe(false, &body(7), 30001, activity(6, 7, 1, false))
            .unwrap());
        assert!(bypass
            .observe(false, &body(8), 30001, activity(7, 9, 1, false))
            .is_err());
        for invalid in ["0", "01", "-1", "18446744073709551616", "1 extra"] {
            assert!(dynamic_ordinal(
                format!("public cache fixture backend 30001 origin {invalid}").as_bytes(),
                30001
            )
            .is_err());
        }
    }

    #[test]
    fn dynamic_resource_receipt_requires_current_authored_profile_and_matching_identity() {
        let safe = serde_json::json!({"metadata":{"resourceVersion":"2"},"spec":{"requestPlugins":[{"type":"ResponseCache","enable":true,"config":{"maxTtl":"60s","graphqlQueries":true}}]}});
        assert!(dynamic_profile_matches(&safe, &safe, "reenabled"));
        assert!(!dynamic_profile_matches(&safe, &safe, "disabled"));
        let mut old = safe.clone();
        old["metadata"]["resourceVersion"] = serde_json::json!("1");
        assert!(!dynamic_profile_matches(&safe, &old, "reenabled"));
        let mut body = safe.clone();
        body["spec"]["responseBodyPlugins"] = serde_json::json!([{"type":"BandwidthLimit","config":{"rate":"100mb"}}]);
        assert!(dynamic_profile_matches(&body, &body, "body-filter"));
        assert!(!dynamic_profile_matches(&body, &safe, "body-filter"));
        assert!(!dynamic_profile_matches(&body, &body, "reenabled"));
        let mut public = safe.clone();
        public["spec"]["requestPlugins"][0]["config"] = serde_json::json!({"maxTtl":"60s","sharePublicGet":true});
        assert!(dynamic_profile_matches(&public, &public, "public-get"));
        assert!(dynamic_profile_matches(&public, &public, "detached"));
        assert!(!dynamic_profile_matches(&safe, &public, "public-get"));
    }

    #[test]
    fn static_and_dynamic_plugin_fixtures_are_real_typed_accepted_profiles() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("integration/conf/EdgionPlugins/ResponseCache");
        for path in [
            "10_EdgionPlugins_response-cache.yaml",
            "DynamicTest/initial/10_EdgionPlugins.yaml",
            "DynamicTest/updates/disable/10_EdgionPlugins.yaml",
            "DynamicTest/updates/reenable/10_EdgionPlugins.yaml",
            "DynamicTest/updates/body-filter/10_EdgionPlugins.yaml",
        ] {
            let text = std::fs::read_to_string(root.join(path)).unwrap();
            let plugins: edgion_resources::EdgionPlugins = edgion_resources::yaml::from_str(&text).unwrap();
            assert!(plugins.validate_plugins().is_empty(), "invalid typed fixture {path}");
            assert!(plugins.spec.request_plugins.as_ref().unwrap().iter().any(|entry| {
                matches!(&entry.plugin, edgion_resources::EdgionPlugin::KeyAuth(config)
                    if config.hide_credentials && config.upstream_header_fields.is_empty() && config.anonymous.is_none())
            }));
        }
    }
    #[test]
    fn kubernetes_cache_profiles_cover_the_compression_vary_header() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("k8s/conf/EdgionPlugins/ResponseCache");
        for path in [
            "10_EdgionPlugins_response-cache.yaml",
            "DynamicTest/initial/10_EdgionPlugins.yaml",
            "DynamicTest/updates/disable/10_EdgionPlugins.yaml",
            "DynamicTest/updates/reenable/10_EdgionPlugins.yaml",
            "DynamicTest/updates/body-filter/10_EdgionPlugins.yaml",
            "DynamicTest/updates/public-get/10_EdgionPlugins.yaml",
        ] {
            let text = std::fs::read_to_string(root.join(path)).unwrap();
            let plugins: edgion_resources::EdgionPlugins = edgion_resources::yaml::from_str(&text).unwrap();
            assert!(plugins.validate_plugins().is_empty(), "invalid typed fixture {path}");
            assert!(
                plugins.spec.request_plugins.as_ref().unwrap().iter().any(|entry| {
                    matches!(&entry.plugin, edgion_resources::EdgionPlugin::ResponseCache(config)
                    if config.vary.iter().any(|source| matches!(source,
                        edgion_resources::common::KeyGet::Header { name } if name == "accept-encoding")))
                }),
                "missing compression variation in {path}"
            );
        }
    }

    #[test]
    fn bounded_origin_reply_rejects_missing_duplicate_extra_and_non_u64_fields() {
        assert_eq!(decode_count(br#"{"count":0}"#).unwrap(), 0);
        assert_eq!(decode_count(br#"{"count":18446744073709551615}"#).unwrap(), u64::MAX);
        for invalid in [
            br#"{}"#.as_slice(),
            br#"{"count":1,"extra":0}"#,
            br#"{"count":1,"count":2}"#,
            br#"{"count":-1}"#,
            br#"{"count":1.0}"#,
            br#"{"count":18446744073709551616}"#,
            br#"{"count":0}{}"#,
        ] {
            assert!(decode_count(invalid).is_err());
        }
        assert!(decode_count(&[b' '; 257]).is_err());
        assert_eq!(add_count(u64::MAX - 1, 1).unwrap(), u64::MAX);
        assert!(add_count(u64::MAX, 1).is_err());
    }
    #[test]
    fn direct_observation_urls_preserve_ipv6_and_reject_unknown_targets_before_send() {
        let url = observation_url("::1", "dsl-query-lookup-static", 30001, false).unwrap();
        assert_eq!(
            url.as_str(),
            "http://[::1]:30001/response-cache/observations/dsl-query-lookup-static"
        );
        assert_eq!(
            observation_url("127.0.0.1", "response-cache-static", 30002, true)
                .unwrap()
                .path(),
            "/response-cache/observations/response-cache-static/reset"
        );
        assert!(observation_url("127.0.0.1", "unknown", 30001, false).is_err());
        assert!(observation_url("127.0.0.1", "response-cache-static", 30003, false).is_err());
        assert!(observation_url("", "response-cache-static", 30001, false).is_err());
    }
}
