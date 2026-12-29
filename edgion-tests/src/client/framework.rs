// Test framework core

use async_trait::async_trait;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::port_config::{PortKind, SuitePorts};

type ContextResolver = dyn Fn(&TestContext, &str, PortKind) -> Result<TestContext, String> + Send + Sync;

type PortResolver = dyn Fn(&str, PortKind) -> Result<SuitePorts, String> + Send + Sync;

fn configured_host_or(value: Option<String>, fallback: &str) -> String {
    value
        .filter(|host| !host.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

pub fn env_host_or(name: &str, fallback: &str) -> String {
    configured_host_or(std::env::var(name).ok(), fallback)
}

/// Hosts for querying state held by test-server processes.
///
/// Kubernetes test servers have multiple replicas, so in-memory observations
/// must be read from every live Pod endpoint instead of through the Service.
pub fn test_backend_hosts(ctx: &TestContext) -> Vec<String> {
    if std::env::var("EDGION_TEST_K8S_MODE").as_deref() == Ok("true") {
        let hosts = std::env::var("EDGION_TEST_BACKEND_ENDPOINT_IPS")
            .ok()
            .into_iter()
            .flat_map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|host| !host.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        if !hosts.is_empty() {
            return hosts;
        }
    }
    vec![env_host_or("TEST_SERVER_HOST", &ctx.target_host)]
}

/// Test context - contains all configuration information needed for testing
#[derive(Clone)]
pub struct TestContext {
    pub target_host: String,
    pub http_port: u16,
    pub grpc_port: u16,
    pub websocket_port: u16,
    pub tcp_port: u16,
    pub tcp_filtered_port: u16, // For testing sectionName matching
    pub udp_port: u16,
    pub https_port: u16,
    pub grpc_https_port: u16,
    pub admin_port: u16, // Controller Admin API port
    pub http_client: reqwest::Client,
    pub http_host: Option<String>,
    pub grpc_host: Option<String>,
    #[allow(dead_code)]
    pub gateway: bool,
    #[allow(dead_code)]
    pub verbose: bool,
    pub access_log_path: PathBuf,
    /// Bearer token for Controller Admin API calls (token-only model).
    /// Read from EDGION_TEST_ADMIN_TOKEN / EDGION_ADMIN_TOKEN env vars or
    /// ~/.edgion/token at startup. The harness exports EDGION_ADMIN_TOKEN for the
    /// controller process and the same value here, so the bearer always matches
    /// the controller's registered pre-shared admin token.
    pub admin_token: Option<String>,
}

fn listener_attachment_matches(kind: &str, field: &str, attachment: &serde_json::Value, expected: &str) -> bool {
    if kind == "HTTPRoute" && field == "resolvedListeners" {
        attachment.as_str() == Some(expected)
    } else {
        attachment["listenerName"] == expected
    }
}

impl TestContext {
    fn resolve_target_ip(target_host: &str) -> Option<IpAddr> {
        if target_host.eq_ignore_ascii_case("localhost") {
            return Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        }

        if let Ok(ip) = target_host.parse::<IpAddr>() {
            return Some(ip);
        }

        (target_host, 0)
            .to_socket_addrs()
            .ok()
            .and_then(|mut addrs| addrs.next())
            .map(|addr| addr.ip())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        target_host: String,
        http_port: u16,
        grpc_port: u16,
        websocket_port: u16,
        tcp_port: u16,
        tcp_filtered_port: u16,
        udp_port: u16,
        https_port: u16,
        grpc_https_port: u16,
        admin_port: u16,
        http_host: Option<String>,
        grpc_host: Option<String>,
        gateway: bool,
        verbose: bool,
        access_log_path: PathBuf,
    ) -> Self {
        // Binaries install the rustls provider in `main`; unit tests build contexts directly.
        #[cfg(test)]
        crate::install_test_crypto_provider();
        let http_client = Self::build_http_client(
            &target_host,
            https_port,
            grpc_https_port,
            http_host.as_deref(),
            grpc_host.as_deref(),
        );

        // Load admin token for Controller Admin API calls (token-only model).
        // Priority: EDGION_TEST_ADMIN_TOKEN env var > EDGION_ADMIN_TOKEN env var
        // (the same pre-shared token the controller registers) > ~/.edgion/token
        // file.
        let admin_token = std::env::var("EDGION_TEST_ADMIN_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("EDGION_ADMIN_TOKEN").ok().filter(|s| !s.is_empty()))
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .and_then(|h| std::fs::read_to_string(format!("{}/.edgion/token", h)).ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });

        Self {
            target_host,
            http_port,
            grpc_port,
            websocket_port,
            tcp_port,
            tcp_filtered_port,
            udp_port,
            https_port,
            grpc_https_port,
            admin_port,
            http_client,
            http_host,
            grpc_host,
            gateway,
            verbose,
            access_log_path,
            admin_token,
        }
    }

    fn tls_dns_overrides<'a>(
        target_host: &str,
        https_port: u16,
        grpc_https_port: u16,
        http_host: Option<&'a str>,
        grpc_host: Option<&'a str>,
    ) -> Vec<(&'a str, SocketAddr)> {
        let Some(ip) = Self::resolve_target_ip(target_host) else {
            return Vec::new();
        };
        http_host
            .map(|host| (host, SocketAddr::new(ip, https_port)))
            .into_iter()
            .chain(grpc_host.map(|host| (host, SocketAddr::new(ip, grpc_https_port))))
            .collect()
    }

    fn build_http_client(
        target_host: &str,
        https_port: u16,
        grpc_https_port: u16,
        http_host: Option<&str>,
        grpc_host: Option<&str>,
    ) -> reqwest::Client {
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .danger_accept_invalid_certs(true)
            .no_proxy();
        for (host, address) in Self::tls_dns_overrides(target_host, https_port, grpc_https_port, http_host, grpc_host) {
            builder = builder.resolve(host, address);
        }
        builder.build().expect("Failed to create HTTP client")
    }

    /// Rebind TLS authorities and their client DNS overrides after selecting ports.
    /// Retain the context's captured credentials and all unrelated run settings.
    pub fn with_tls_hosts(&self, http_host: String, grpc_host: String) -> Self {
        let mut ctx = self.clone();
        ctx.http_host = Some(http_host);
        ctx.grpc_host = Some(grpc_host);
        ctx.http_client = Self::build_http_client(
            &ctx.target_host,
            ctx.https_port,
            ctx.grpc_https_port,
            ctx.http_host.as_deref(),
            ctx.grpc_host.as_deref(),
        );
        ctx
    }

    /// Create a copy with an overridden HTTP port.
    pub fn with_http_port(&self, port: u16) -> Self {
        let mut ctx = self.clone();
        ctx.http_port = port;
        ctx
    }

    pub fn with_ports(&self, ports: &SuitePorts) -> Self {
        let mut ctx = self.clone();
        if let Some(port) = ports.http {
            ctx.http_port = port;
            ctx.websocket_port = port;
        }
        if let Some(port) = ports.https {
            ctx.https_port = port;
        }
        if let Some(port) = ports.grpc {
            ctx.grpc_port = port;
        }
        if let Some(port) = ports.grpc_tls {
            ctx.grpc_https_port = port;
        }
        if let Some(port) = ports.tcp.or(ports.tls) {
            ctx.tcp_port = port;
        }
        if let Some(port) = ports.tcp_filtered {
            ctx.tcp_filtered_port = port;
        }
        if let Some(port) = ports.udp {
            ctx.udp_port = port;
        }
        ctx
    }

    pub fn http_url(&self) -> String {
        format!("http://{}:{}", self.target_host, self.http_port)
    }

    #[allow(dead_code)]
    pub fn grpc_url(&self) -> String {
        format!("http://{}:{}", self.target_host, self.grpc_port)
    }

    pub fn edgion_plugins_url(&self) -> String {
        format!("http://{}:{}", self.target_host, self.http_port)
    }

    pub fn websocket_url(&self) -> String {
        format!("ws://{}:{}/ws", self.target_host, self.websocket_port)
    }

    pub fn tcp_addr(&self) -> String {
        format!("{}:{}", self.target_host, self.tcp_port)
    }

    pub fn tcp_filtered_addr(&self) -> String {
        format!("{}:{}", self.target_host, self.tcp_filtered_port)
    }

    pub fn udp_addr(&self) -> String {
        format!("{}:{}", self.target_host, self.udp_port)
    }

    #[allow(dead_code)]
    pub fn https_url(&self) -> String {
        format!("https://{}:{}", self.target_host, self.https_port)
    }

    #[allow(dead_code)]
    pub fn grpc_https_url(&self) -> String {
        format!("https://{}:{}", self.target_host, self.grpc_https_port)
    }

    /// Get the Admin API base URL (Controller)
    pub fn admin_api_url(&self) -> String {
        if let Ok(url) = std::env::var("EDGION_TEST_ADMIN_API_URL") {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return trimmed.trim_end_matches('/').to_string();
            }
        }
        format!("http://{}:{}", self.target_host, self.admin_port)
    }

    /// Wait until a Controller-resolved listener attachment has reached both
    /// the Controller's published view and the Gateway's consumed view.
    pub async fn wait_for_listener_projection(
        &self,
        kind: &str,
        namespace: &str,
        name: &str,
        attachment_field: &str,
        listener_name: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut last_error: String;
        loop {
            last_error = match self
                .listener_projection_matches(kind, namespace, name, attachment_field, listener_name)
                .await
            {
                Ok(true) => return Ok(()),
                Ok(false) => format!("listener {listener_name} has not reached both projections"),
                Err(error) => error,
            };
            if Instant::now() >= deadline {
                return Err(last_error);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn listener_projection_matches(
        &self,
        kind: &str,
        namespace: &str,
        name: &str,
        attachment_field: &str,
        listener_name: &str,
    ) -> Result<bool, String> {
        let gateway_url = std::env::var("EDGION_TEST_GATEWAY_ADMIN_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| format!("http://{}:12001", self.target_host));
        for (base, prefix, token) in [
            (self.admin_api_url(), "configserver", self.admin_token.clone()),
            (
                gateway_url,
                "configclient",
                std::env::var("EDGION_GATEWAY_ADMIN_TOKEN")
                    .ok()
                    .or_else(|| self.admin_token.clone()),
            ),
        ] {
            let mut request = self
                .http_client
                .get(format!("{}/{prefix}/{kind}/list", base.trim_end_matches('/')))
                .timeout(Duration::from_secs(2));
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            let response = request
                .send()
                .await
                .map_err(|error| format!("{prefix} request failed: {error}"))?;
            let status = response.status();
            let body: serde_json::Value = response
                .error_for_status()
                .map_err(|error| format!("{prefix} returned {status}: {error}"))?
                .json()
                .await
                .map_err(|error| format!("{prefix} returned invalid JSON: {error}"))?;
            if body["success"] != true {
                return Err(format!("{prefix} resource listing failed"));
            }
            let resources = body["data"]
                .as_array()
                .ok_or_else(|| format!("{prefix} response has no data array"))?;
            let resource = resources
                .iter()
                .find(|item| item["metadata"]["namespace"] == namespace && item["metadata"]["name"] == name)
                .ok_or_else(|| format!("{namespace}/{name} is absent from {prefix}"))?;
            let attachments = resource["spec"][attachment_field]
                .as_array()
                .ok_or_else(|| format!("{namespace}/{name} has no {attachment_field} in {prefix}"))?;
            if !attachments
                .iter()
                .any(|listener| listener_attachment_matches(kind, attachment_field, listener, listener_name))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Create a metrics client for this context
    pub fn metrics_client(&self) -> crate::metrics_helper::MetricsClient {
        crate::metrics_helper::MetricsClient::from_host_port(&self.target_host, 12090)
    }

    /// Create an access log client for this context (Gateway Admin API port 12001)
    pub fn access_log_client(&self) -> crate::access_log_client::AccessLogClient {
        crate::access_log_client::AccessLogClient::from_host_port(&self.target_host, 12001)
    }

    /// Fetch backend metrics filtered by test_key
    pub async fn fetch_backend_metrics_by_key(
        &self,
        test_key: &str,
    ) -> anyhow::Result<Vec<crate::metrics_helper::BackendMetric>> {
        self.metrics_client().fetch_backend_metrics_by_key(test_key).await
    }

    /// Analyze LB distribution for a test_key
    pub async fn analyze_lb_distribution(
        &self,
        test_key: &str,
    ) -> anyhow::Result<crate::metrics_helper::LbDistributionAnalysis> {
        self.metrics_client().analyze_lb_distribution(test_key).await
    }

    /// Apply a YAML/JSON resource to the Controller via Admin API.
    /// Extracts kind and namespace from the resource metadata to build the
    /// correct `/api/v1/namespaced/{kind}/{namespace}` URL.
    /// Uses PUT (update) first; falls back to POST (create) on 404.
    pub async fn apply_yaml(&self, yaml_content: &str) -> Result<(), String> {
        let value: serde_json::Value =
            edgion_resources::yaml::from_str(yaml_content).map_err(|e| format!("Invalid YAML: {}", e))?;

        let kind = value["kind"].as_str().ok_or("Missing 'kind' in YAML")?;
        let namespace = value["metadata"]["namespace"].as_str().unwrap_or("default");
        let name = value["metadata"]["name"]
            .as_str()
            .ok_or("Missing 'metadata.name' in YAML")?;

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|e| format!("Failed to create HTTP client: {}", e))?;

        let update_url = format!(
            "{}/api/v1/namespaced/{}/{}/{}",
            self.admin_api_url(),
            kind,
            namespace,
            name
        );
        let explicit_cas = crate::admin_apply::has_explicit_resource_version(&value);
        let body = yaml_content.to_string();
        let token = self.admin_token.clone();
        let send_put = || {
            let mut request = client
                .put(&update_url)
                .header("Content-Type", "application/x-yaml")
                .body(body.clone());
            if let Some(ref token) = token {
                request = request.header("Authorization", format!("Bearer {}", token));
            }
            async move { request.send().await.map_err(anyhow::Error::from) }
        };
        let response = if explicit_cas {
            send_put().await.map_err(|e| format!("Admin API PUT failed: {}", e))?
        } else {
            crate::admin_apply::put_unconditional_with_conflict_retry(send_put)
                .await
                .map_err(|e| format!("Admin API PUT failed: {:#}", e))?
        };

        if response.status().is_success() {
            return Ok(());
        }

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            let create_url = format!("{}/api/v1/namespaced/{}/{}", self.admin_api_url(), kind, namespace);
            let mut post_req = client
                .post(&create_url)
                .header("Content-Type", "application/x-yaml")
                .body(yaml_content.to_string());
            if let Some(ref token) = self.admin_token {
                post_req = post_req.header("Authorization", format!("Bearer {}", token));
            }
            let response = post_req
                .send()
                .await
                .map_err(|e| format!("Admin API POST failed: {}", e))?;

            if response.status().is_success() {
                return Ok(());
            }
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!("Admin API POST returned {}: {}", status, body));
        }

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        Err(format!("Admin API PUT returned {}: {}", status, body))
    }

    /// Delete a resource from the Controller via Admin API.
    pub async fn delete_resource(&self, kind: &str, namespace: &str, name: &str) -> Result<(), String> {
        let url = format!(
            "{}/api/v1/namespaced/{}/{}/{}",
            self.admin_api_url(),
            kind,
            namespace,
            name
        );
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|e| format!("Failed to create HTTP client: {}", e))?;

        let mut req = client.delete(&url);
        if let Some(ref token) = self.admin_token {
            req = req.header("Authorization", format!("Bearer {}", token));
        }
        let response = req
            .send()
            .await
            .map_err(|e| format!("Admin API request failed: {}", e))?;

        if response.status().is_success() {
            Ok(())
        } else {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            Err(format!("Admin API returned {}: {}", status, body))
        }
    }
}

/// Test result
#[derive(Debug, Clone)]
pub struct TestResult {
    pub passed: bool,
    pub duration: Duration,
    pub message: Option<String>,
    pub error: Option<String>,
}

impl TestResult {
    pub fn passed(duration: Duration) -> Self {
        Self {
            passed: true,
            duration,
            message: None,
            error: None,
        }
    }

    pub fn passed_with_message(duration: Duration, message: String) -> Self {
        Self {
            passed: true,
            duration,
            message: Some(message),
            error: None,
        }
    }

    pub fn failed(duration: Duration, error: String) -> Self {
        Self {
            passed: false,
            duration,
            message: None,
            error: Some(error),
        }
    }
}

/// Boxed future returned by a test case body.
pub type TestFuture = Pin<Box<dyn Future<Output = TestResult> + Send>>;

/// Test function type.
///
/// This is a reference-counted closure rather than a bare `fn` pointer so a test
/// case can capture parameters (e.g. a downstream/upstream protocol combination)
/// instead of requiring one hand-written `fn` per variant. Plain `fn` items and
/// non-capturing closures still coerce into it through [`TestCase::new`], so
/// existing call sites are unaffected.
pub type TestFn = Arc<dyn Fn(TestContext) -> TestFuture + Send + Sync>;

/// Test case
pub struct TestCase {
    pub name: String,
    #[allow(dead_code)]
    pub description: String,
    pub test_fn: TestFn,
    timeout: Duration,
}

impl TestCase {
    /// Build a test case from any callable body.
    ///
    /// Accepts plain `fn` items, non-capturing closures, and closures that
    /// capture parameters — the last of which is what makes a single case body
    /// reusable across parameter combinations.
    pub fn new<F>(name: impl Into<String>, description: impl Into<String>, test_fn: F) -> Self
    where
        F: Fn(TestContext) -> TestFuture + Send + Sync + 'static,
    {
        Self {
            name: name.into(),
            description: description.into(),
            test_fn: Arc::new(test_fn),
            timeout: Duration::from_secs(30),
        }
    }

    /// Override the default 30-second case timeout for a test whose protocol
    /// deliberately waits on a longer bounded transition.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub async fn run(&self, ctx: &TestContext) -> TestResult {
        let start = Instant::now();

        // Timeout control
        match tokio::time::timeout(self.timeout, (self.test_fn)(ctx.clone())).await {
            Ok(result) => result,
            Err(_) => TestResult::failed(start.elapsed(), format!("Test timed out after {:?}", self.timeout)),
        }
    }
}

/// Suite result
pub struct SuiteResult {
    pub name: String,
    pub test_results: Vec<(String, TestResult)>,
    pub lifecycle_errors: Vec<SuiteLifecycleError>,
    pub duration: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuiteLifecyclePhase {
    Setup,
    Teardown,
}

impl SuiteLifecyclePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Teardown => "teardown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SuiteLifecycleError {
    pub phase: SuiteLifecyclePhase,
    pub message: String,
}

impl SuiteResult {
    pub fn passed_count(&self) -> usize {
        self.test_results.iter().filter(|(_, r)| r.passed).count()
    }

    pub fn failed_count(&self) -> usize {
        self.test_results.iter().filter(|(_, r)| !r.passed).count()
    }

    pub fn total_count(&self) -> usize {
        self.test_results.len()
    }

    pub fn has_failures(&self) -> bool {
        self.failed_count() > 0 || !self.lifecycle_errors.is_empty()
    }
}

/// Test suite trait
#[async_trait]
pub trait TestSuite: Send + Sync {
    fn name(&self) -> &str;
    fn test_cases(&self) -> Vec<TestCase>;

    /// Override the port config key for this suite.
    /// When `Some("HTTPRoute/Backend/WeightedBackend")`, the runner will look up
    /// the HTTP port for that key in ports.json and create a per-suite context.
    /// Default is None (use the runner-level port).
    fn port_key(&self) -> Option<&str> {
        None
    }

    fn port_kind(&self) -> PortKind {
        PortKind::Http
    }

    async fn setup(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn teardown(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn run(&self, ctx: &TestContext) -> SuiteResult {
        let start = Instant::now();
        let test_cases = self.test_cases();
        let mut test_results = Vec::new();

        // Setup
        if let Err(e) = self.setup().await {
            return SuiteResult {
                name: self.name().to_string(),
                test_results,
                lifecycle_errors: vec![SuiteLifecycleError {
                    phase: SuiteLifecyclePhase::Setup,
                    message: e.to_string(),
                }],
                duration: start.elapsed(),
            };
        }

        // Run tests
        for test in test_cases {
            let result = test.run(ctx).await;
            test_results.push((test.name.clone(), result));
        }

        // Teardown
        let lifecycle_errors = self
            .teardown()
            .await
            .err()
            .map(|error| SuiteLifecycleError {
                phase: SuiteLifecyclePhase::Teardown,
                message: error.to_string(),
            })
            .into_iter()
            .collect();

        SuiteResult {
            name: self.name().to_string(),
            test_results,
            lifecycle_errors,
            duration: start.elapsed(),
        }
    }
}

struct ListenerMappedSuite {
    inner: Box<dyn TestSuite>,
    key: &'static str,
    kind: PortKind,
}

#[async_trait]
impl TestSuite for ListenerMappedSuite {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn test_cases(&self) -> Vec<TestCase> {
        self.inner.test_cases()
    }

    fn port_key(&self) -> Option<&str> {
        Some(self.key)
    }

    fn port_kind(&self) -> PortKind {
        self.kind
    }

    async fn setup(&self) -> anyhow::Result<()> {
        self.inner.setup().await
    }

    async fn teardown(&self) -> anyhow::Result<()> {
        self.inner.teardown().await
    }
}

pub fn with_listener(suite: Box<dyn TestSuite>, key: &'static str, kind: PortKind) -> Box<dyn TestSuite> {
    Box::new(ListenerMappedSuite {
        inner: suite,
        key,
        kind,
    })
}

/// Test runner
pub struct TestRunner {
    context: TestContext,
    suites: Vec<Box<dyn TestSuite>>,
    /// Resolves a suite listener contract before invoking the suite.
    context_resolver: Option<Box<ContextResolver>>,
    allow_empty_selection: bool,
}

impl TestRunner {
    pub fn new(context: TestContext) -> Self {
        Self {
            context,
            suites: Vec::new(),
            context_resolver: None,
            allow_empty_selection: false,
        }
    }

    pub fn add_suite(&mut self, suite: Box<dyn TestSuite>) {
        self.suites.push(suite);
    }

    pub fn set_port_resolver(&mut self, resolver: Box<PortResolver>) {
        self.set_context_resolver(Box::new(move |ctx, key, kind| {
            resolver(key, kind).map(|ports| ctx.with_ports(&ports))
        }));
    }

    /// Resolve a complete child context before any suite hooks or traffic.
    pub fn set_context_resolver(&mut self, resolver: Box<ContextResolver>) {
        self.context_resolver = Some(resolver);
    }

    /// Explicitly allow a run that executes no test cases.
    pub fn allow_empty_selection(&mut self) {
        self.allow_empty_selection = true;
    }

    pub async fn run(&self) -> TestResults {
        let mut suite_results = Vec::new();
        let mut run_errors = Vec::new();

        for suite in &self.suites {
            let ctx = match (suite.port_key(), &self.context_resolver) {
                (Some(key), Some(resolver)) => match resolver(&self.context, key, suite.port_kind()) {
                    Ok(ctx) => ctx,
                    Err(error) => {
                        run_errors.push(format!("suite `{}` port resolution failed: {error}", suite.name()));
                        continue;
                    }
                },
                _ => self.context.clone(),
            };
            let result = suite.run(&ctx).await;
            suite_results.push(result);
        }

        if !self.allow_empty_selection && suite_results.iter().map(SuiteResult::total_count).sum::<usize>() == 0 {
            run_errors.push("test selection executed zero test cases".to_string());
        }

        TestResults {
            suite_results,
            run_errors,
        }
    }
}

/// Test result
pub struct TestResults {
    pub suite_results: Vec<SuiteResult>,
    pub run_errors: Vec<String>,
}

impl TestResults {
    pub fn total_passed(&self) -> usize {
        self.suite_results.iter().map(|s| s.passed_count()).sum()
    }

    pub fn total_failed(&self) -> usize {
        self.suite_results.iter().map(|s| s.failed_count()).sum()
    }

    pub fn total_tests(&self) -> usize {
        self.suite_results.iter().map(|s| s.total_count()).sum()
    }

    pub fn pass_rate(&self) -> f64 {
        let total = self.total_tests();
        if total == 0 {
            return 0.0;
        }
        (self.total_passed() as f64 / total as f64) * 100.0
    }

    pub fn has_failures(&self) -> bool {
        !self.run_errors.is_empty() || self.suite_results.iter().any(SuiteResult::has_failures)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn listener_projection_uses_exact_http_route_keys_and_preserves_tls_objects() {
        use serde_json::json;
        let expected = "0.0.0.0:31149/HTTP";
        assert!(super::listener_attachment_matches(
            "HTTPRoute",
            "resolvedListeners",
            &json!(expected),
            expected
        ));
        for invalid in [
            json!("0.0.0.0:31148/HTTP"),
            json!("0.0.0.0:31149/HTTPS"),
            json!({"listenerName": expected}),
        ] {
            assert!(!super::listener_attachment_matches(
                "HTTPRoute",
                "resolvedListeners",
                &invalid,
                expected
            ));
        }
        assert!(super::listener_attachment_matches(
            "TLSRoute",
            "resolvedListeners",
            &json!({"listenerName":"tls"}),
            "tls"
        ));
        assert!(!super::listener_attachment_matches(
            "TLSRoute",
            "resolvedListeners",
            &json!({"listenerName":"other"}),
            "tls"
        ));
        assert!(!super::listener_attachment_matches(
            "TLSRoute",
            "resolvedListeners",
            &json!("tls"),
            "tls"
        ));
    }

    use super::*;
    use anyhow::bail;

    struct LifecycleSuite {
        setup_fails: bool,
        teardown_fails: bool,
    }

    #[async_trait]
    impl TestSuite for LifecycleSuite {
        fn name(&self) -> &str {
            "lifecycle"
        }

        fn test_cases(&self) -> Vec<TestCase> {
            vec![TestCase::new("passes", "", |_| {
                Box::pin(async { TestResult::passed(Duration::ZERO) })
            })]
        }

        async fn setup(&self) -> anyhow::Result<()> {
            if self.setup_fails {
                bail!("setup sentinel");
            }
            Ok(())
        }

        async fn teardown(&self) -> anyhow::Result<()> {
            if self.teardown_fails {
                bail!("teardown sentinel");
            }
            Ok(())
        }
    }

    fn context() -> TestContext {
        TestContext::new(
            "127.0.0.1".to_string(),
            1,
            1,
            1,
            1,
            1,
            1,
            1,
            1,
            1,
            None,
            None,
            false,
            false,
            PathBuf::from("unused.log"),
        )
    }

    #[tokio::test]
    async fn setup_failure_fails_the_run() {
        let mut runner = TestRunner::new(context());
        runner.allow_empty_selection();
        runner.add_suite(Box::new(LifecycleSuite {
            setup_fails: true,
            teardown_fails: false,
        }));

        let results = runner.run().await;

        assert!(results.has_failures());
        assert!(results.run_errors.is_empty());
        assert_eq!(results.suite_results[0].lifecycle_errors.len(), 1);
        assert_eq!(
            results.suite_results[0].lifecycle_errors[0].phase,
            SuiteLifecyclePhase::Setup
        );
    }

    #[tokio::test]
    async fn teardown_failure_fails_the_run_after_cases_execute() {
        let mut runner = TestRunner::new(context());
        runner.add_suite(Box::new(LifecycleSuite {
            setup_fails: false,
            teardown_fails: true,
        }));

        let results = runner.run().await;

        assert_eq!(results.total_passed(), 1);
        assert!(results.has_failures());
        assert_eq!(
            results.suite_results[0].lifecycle_errors[0].phase,
            SuiteLifecyclePhase::Teardown
        );
    }

    #[tokio::test]
    async fn empty_selection_fails_unless_explicitly_allowed() {
        let runner = TestRunner::new(context());
        let results = runner.run().await;
        assert!(results.has_failures());
        assert_eq!(results.pass_rate(), 0.0);

        let mut runner = TestRunner::new(context());
        runner.allow_empty_selection();
        let results = runner.run().await;
        assert!(!results.has_failures());
        assert!(results.run_errors.is_empty());
    }

    #[tokio::test]
    async fn port_resolution_error_skips_the_suite_and_fails_the_run() {
        struct PortSuite;

        #[async_trait]
        impl TestSuite for PortSuite {
            fn name(&self) -> &str {
                "port suite"
            }

            fn test_cases(&self) -> Vec<TestCase> {
                vec![TestCase::new("must not run", "", |_| {
                    Box::pin(async { panic!("suite ran with an unresolved listener") })
                })]
            }

            fn port_key(&self) -> Option<&str> {
                Some("missing")
            }
        }

        let mut runner = TestRunner::new(context());
        runner.add_suite(Box::new(PortSuite));
        runner.set_port_resolver(Box::new(|key, _| Err(format!("missing `{key}`"))));

        let results = runner.run().await;

        assert!(results.has_failures());
        assert_eq!(results.total_tests(), 0);
        assert!(results
            .run_errors
            .iter()
            .any(|error| error.contains("port resolution failed")));
    }

    #[tokio::test]
    async fn mapped_suite_updates_only_its_declared_protocol_port() {
        struct GrpcPortSuite;

        #[async_trait]
        impl TestSuite for GrpcPortSuite {
            fn name(&self) -> &str {
                "gRPC port suite"
            }

            fn test_cases(&self) -> Vec<TestCase> {
                vec![TestCase::new("uses mapped gRPC port", "", |ctx| {
                    Box::pin(async move {
                        if ctx.grpc_port == 4242 && ctx.http_port == 1 {
                            TestResult::passed(Duration::ZERO)
                        } else {
                            TestResult::failed(
                                Duration::ZERO,
                                format!("unexpected HTTP/gRPC ports: {}/{}", ctx.http_port, ctx.grpc_port),
                            )
                        }
                    })
                })]
            }
        }

        let mut runner = TestRunner::new(context());
        runner.add_suite(with_listener(Box::new(GrpcPortSuite), "grpc", PortKind::Grpc));
        runner.set_port_resolver(Box::new(|key, kind| {
            assert_eq!(key, "grpc");
            assert_eq!(kind, PortKind::Grpc);
            Ok(SuitePorts {
                grpc: Some(4242),
                ..SuitePorts::default()
            })
        }));

        let results = runner.run().await;
        assert!(!results.has_failures());
        assert_eq!(results.total_passed(), 1);
    }

    #[tokio::test]
    async fn mapped_tcp_suite_receives_secondary_listener_ports() {
        struct TcpPortSuite;

        #[async_trait]
        impl TestSuite for TcpPortSuite {
            fn name(&self) -> &str {
                "TCP port suite"
            }

            fn test_cases(&self) -> Vec<TestCase> {
                vec![TestCase::new("uses both TCP ports", "", |ctx| {
                    Box::pin(async move {
                        if ctx.tcp_port == 4242 && ctx.tcp_filtered_port == 4243 {
                            TestResult::passed(Duration::ZERO)
                        } else {
                            TestResult::failed(
                                Duration::ZERO,
                                format!("unexpected TCP ports: {}/{}", ctx.tcp_port, ctx.tcp_filtered_port),
                            )
                        }
                    })
                })]
            }
        }

        let mut runner = TestRunner::new(context());
        runner.add_suite(with_listener(Box::new(TcpPortSuite), "tcp", PortKind::Tcp));
        runner.set_port_resolver(Box::new(|_, _| {
            Ok(SuitePorts {
                tcp: Some(4242),
                tcp_filtered: Some(4243),
                ..SuitePorts::default()
            })
        }));

        let results = runner.run().await;
        assert!(!results.has_failures());
        assert_eq!(results.total_passed(), 1);
    }

    #[test]
    fn configured_host_uses_nonblank_override_or_fallback() {
        assert_eq!(
            configured_host_or(Some("fixture.edgion-test.svc.cluster.local".to_string()), "127.0.0.1"),
            "fixture.edgion-test.svc.cluster.local"
        );
        assert_eq!(configured_host_or(Some("  ".to_string()), "127.0.0.1"), "127.0.0.1");
        assert_eq!(configured_host_or(None, "127.0.0.1"), "127.0.0.1");
    }
    #[test]
    fn tls_rebinding_uses_effective_dns_ports_and_retains_run_state() {
        for target in ["192.0.2.20", "2001:db8::20"] {
            let mut base = context();
            base.target_host = target.to_string();
            base.admin_token = Some("captured-test-token".to_string());
            let selected = base
                .with_ports(&SuitePorts {
                    https: Some(31285),
                    grpc_tls: Some(31200),
                    ..SuitePorts::default()
                })
                .with_tls_hosts("port-only.example.com".to_string(), "grpc.example.com".to_string());
            assert_eq!(selected.admin_token, base.admin_token);
            assert_eq!(selected.access_log_path, base.access_log_path);
            assert_eq!(selected.http_port, base.http_port);
            assert_eq!(selected.target_host, base.target_host);
            let dns = TestContext::tls_dns_overrides(
                &selected.target_host,
                selected.https_port,
                selected.grpc_https_port,
                selected.http_host.as_deref(),
                selected.grpc_host.as_deref(),
            );
            let ip = target.parse::<IpAddr>().unwrap();
            assert_eq!(
                dns,
                vec![
                    ("port-only.example.com", SocketAddr::new(ip, 31285)),
                    ("grpc.example.com", SocketAddr::new(ip, 31200))
                ]
            );
        }
    }

    #[tokio::test]
    async fn context_resolution_precedes_hooks_and_preserves_lifecycle_and_names() {
        use std::sync::Mutex;
        struct Probe(Arc<Mutex<Vec<&'static str>>>);
        #[async_trait]
        impl TestSuite for Probe {
            fn name(&self) -> &str {
                "context probe"
            }
            fn test_cases(&self) -> Vec<TestCase> {
                let events = self.0.clone();
                vec![TestCase::new("selected context", "", move |ctx| {
                    let events = events.clone();
                    Box::pin(async move {
                        events.lock().unwrap().push("case");
                        assert_eq!(ctx.http_host.as_deref(), Some("port-only.example.com"));
                        assert_eq!(ctx.https_port, 31285);
                        TestResult::passed(Duration::ZERO)
                    })
                })]
            }
            async fn setup(&self) -> anyhow::Result<()> {
                self.0.lock().unwrap().push("setup");
                Ok(())
            }
            async fn teardown(&self) -> anyhow::Result<()> {
                self.0.lock().unwrap().push("teardown");
                Ok(())
            }
        }
        for fail in [true, false] {
            let events = Arc::new(Mutex::new(Vec::new()));
            let mut runner = TestRunner::new(context());
            runner.add_suite(with_listener(Box::new(Probe(events.clone())), "probe", PortKind::Https));
            runner.set_context_resolver(Box::new(move |base, _, _| {
                if fail {
                    Err("missing required listener".to_string())
                } else {
                    Ok(base
                        .with_ports(&SuitePorts {
                            https: Some(31285),
                            ..SuitePorts::default()
                        })
                        .with_tls_hosts("port-only.example.com".to_string(), "grpc.example.com".to_string()))
                }
            }));
            let result = runner.run().await;
            assert_eq!(result.has_failures(), fail);
            if fail {
                assert!(events.lock().unwrap().is_empty());
                assert!(result.suite_results.is_empty());
            } else {
                assert_eq!(*events.lock().unwrap(), vec!["setup", "case", "teardown"]);
                assert_eq!(result.suite_results[0].name, "context probe");
                assert_eq!(result.suite_results[0].test_results[0].0, "selected context");
            }
        }
    }
}
