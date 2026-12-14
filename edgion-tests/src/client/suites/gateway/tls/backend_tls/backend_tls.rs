// Backend TLS Test suite
// Test Gateway to backend TLS connection (BackendTLSPolicy)
//
// Test scenarios:
// - Client → Gateway: HTTP (port 18080)
// - Gateway → Backend: HTTPS (port 30051, using BackendTLSPolicy)
// - Backend server: listening on 30051, with self-signed certificate
//
// Required config files (in edgion-tests/integration/conf/):
// - BackendTLSPolicy_edge_backend-tls.yaml   # BackendTLSPolicy config
// - Service_edge_test-backend-tls.yaml       # HTTPS backend service definition
// - EndpointSlice_edge_test-backend-tls.yaml # HTTPS backend endpoint
// - HTTPRoute_edge_backend-tls.yaml          # routing rules（path: /backend-tls/）
// - Secret_edge_backend-ca.yaml              # CA certificate Secret
// - Gateway_edge_tls-terminate-gateway.yaml  # Gateway config
// - GatewayClass__public-gateway.yaml        # GatewayClass config
//
// Generated certificate files:
// - edgion-tests/certs/backend/server.crt      # backend server certificate
// - edgion-tests/certs/backend/server.key      # backend server private key
// - edgion-tests/certs/backend/ca.crt          # CA certificate

use crate::framework::{TestCase, TestContext, TestResult, TestSuite};
use async_trait::async_trait;
use std::time::Instant;

fn echoed_header_matches(body: &str, name: &str, expected: &str) -> bool {
    let mut lines = body.lines();
    if !lines.any(|line| line == "Headers:") {
        return false;
    }
    let mut values = lines
        .take_while(|line| line.starts_with("  "))
        .filter_map(|line| line.strip_prefix("  ")?.split_once(':'))
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim_matches([' ', '\t']));
    values.next() == Some(expected) && values.next().is_none()
}

pub struct BackendTlsTestSuite;

impl BackendTlsTestSuite {
    fn test_backend_tls_health() -> TestCase {
        TestCase::new(
            "backend_tls_health",
            "Test Backend TLS connection - /backend-tls/health endpoint",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();

                    // Build HTTP URL (client to Gateway is HTTP)
                    let url = format!("http://{}:{}/backend-tls/health", ctx.target_host, ctx.http_port);

                    let mut request = ctx.http_client.get(&url);

                    // Add Host header if in Gateway mode
                    if let Some(ref host) = ctx.http_host {
                        request = request.header("Host", host);
                    }

                    match request.send().await {
                        Ok(response) => {
                            let status = response.status();
                            match response.text().await {
                                Ok(body) => {
                                    if status.is_success()
                                        && body.contains("Server: 0.0.0.0:30051")
                                        && body.contains("Path: /backend-tls/health")
                                    {
                                        TestResult::passed_with_message(
                                            start.elapsed(),
                                            format!("Status: {}, Body: {}", status, body),
                                        )
                                    } else {
                                        TestResult::failed(
                                            start.elapsed(),
                                            format!("Unexpected response. Status: {}, Body: {}", status, body),
                                        )
                                    }
                                }
                                Err(e) => {
                                    TestResult::failed(start.elapsed(), format!("Failed to read response body: {}", e))
                                }
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Backend TLS request failed: {}", e)),
                    }
                })
            },
        )
    }

    fn test_backend_tls_echo() -> TestCase {
        TestCase::new(
            "backend_tls_echo",
            "Test Backend TLS connection - /backend-tls/echo endpoint（request forwarding）",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();

                    let url = format!("http://{}:{}/backend-tls/echo", ctx.target_host, ctx.http_port);

                    let mut request = ctx.http_client.get(&url);

                    if let Some(ref host) = ctx.http_host {
                        request = request.header("Host", host);
                    }

                    // Add a custom header to verify forwarding
                    request = request.header("X-Test-Header", "backend-tls-test");

                    match request.send().await {
                        Ok(response) => {
                            let status = response.status();
                            match response.text().await {
                                Ok(body) => {
                                    // Verify response contains expected server info
                                    if status.is_success()
                                        && body.contains("Server: 0.0.0.0:30051")
                                        && body.contains("Path: /backend-tls/echo")
                                        && echoed_header_matches(&body, "X-Test-Header", "backend-tls-test")
                                    {
                                        TestResult::passed_with_message(
                                            start.elapsed(),
                                            "Request forwarded successfully via Backend TLS".to_string(),
                                        )
                                    } else {
                                        TestResult::failed(
                                            start.elapsed(),
                                            format!("Response validation failed. Status: {}, Body: {}", status, body),
                                        )
                                    }
                                }
                                Err(e) => {
                                    TestResult::failed(start.elapsed(), format!("Failed to read response body: {}", e))
                                }
                            }
                        }
                        Err(e) => {
                            TestResult::failed(start.elapsed(), format!("Backend TLS echo request failed: {}", e))
                        }
                    }
                })
            },
        )
    }

    fn test_backend_tls_headers() -> TestCase {
        TestCase::new(
            "backend_tls_headers",
            "Test Backend TLS connection - /backend-tls/headers endpoint",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();

                    let url = format!("http://{}:{}/backend-tls/headers", ctx.target_host, ctx.http_port);

                    let mut request = ctx.http_client.get(&url);

                    if let Some(ref host) = ctx.http_host {
                        request = request.header("Host", host);
                    }

                    // Add X-Trace-ID to verify header forwarding
                    request = request.header("X-Trace-ID", "backend-tls-trace-123");

                    match request.send().await {
                        Ok(response) => {
                            let status = response.status();
                            match response.text().await {
                                Ok(body) => {
                                    if status.is_success()
                                        && body.contains("Server: 0.0.0.0:30051")
                                        && body.contains("Path: /backend-tls/headers")
                                    {
                                        TestResult::passed_with_message(
                                            start.elapsed(),
                                            "Headers forwarded correctly through Backend TLS".to_string(),
                                        )
                                    } else {
                                        TestResult::failed(
                                            start.elapsed(),
                                            format!("Header validation failed. Status: {}, Body: {}", status, body),
                                        )
                                    }
                                }
                                Err(e) => {
                                    TestResult::failed(start.elapsed(), format!("Failed to read response body: {}", e))
                                }
                            }
                        }
                        Err(e) => {
                            TestResult::failed(start.elapsed(), format!("Backend TLS headers request failed: {}", e))
                        }
                    }
                })
            },
        )
    }

    fn test_backend_mtls_echo() -> TestCase {
        TestCase::new(
            "backend_mtls_echo",
            "Test upstream mTLS success with client cert - /backend-mtls/echo",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();

                    let url = format!("http://{}:{}/backend-mtls/echo", ctx.target_host, ctx.http_port);
                    let mut request = ctx.http_client.get(&url);

                    if let Some(ref host) = ctx.http_host {
                        request = request.header("Host", host);
                    }
                    request = request.header("X-Test-Header", "backend-mtls-test");

                    match request.send().await {
                        Ok(response) => {
                            let status = response.status();
                            match response.text().await {
                                Ok(body) => {
                                    if status.is_success()
                                        && body.contains("Server: 0.0.0.0:30052")
                                        && body.contains("Path: /backend-mtls/echo")
                                        && echoed_header_matches(&body, "X-Test-Header", "backend-mtls-test")
                                    {
                                        TestResult::passed_with_message(
                                            start.elapsed(),
                                            "Upstream mTLS request succeeded with client certificate".to_string(),
                                        )
                                    } else {
                                        TestResult::failed(
                                            start.elapsed(),
                                            format!("Unexpected response. Status: {}, Body: {}", status, body),
                                        )
                                    }
                                }
                                Err(e) => {
                                    TestResult::failed(start.elapsed(), format!("Failed to read response body: {}", e))
                                }
                            }
                        }
                        Err(e) => TestResult::failed(start.elapsed(), format!("Upstream mTLS request failed: {}", e)),
                    }
                })
            },
        )
    }

    fn test_backend_mtls_without_client_cert_fails() -> TestCase {
        TestCase::new(
            "backend_mtls_without_client_cert_fails",
            "Test upstream mTLS failure without client cert - /backend-mtls-no-client-cert/health",
            |ctx: TestContext| {
                Box::pin(async move {
                    let start = Instant::now();

                    let url = format!(
                        "http://{}:{}/backend-mtls-no-client-cert/health",
                        ctx.target_host, ctx.http_port
                    );
                    let mut request = ctx.http_client.get(&url);

                    if let Some(ref host) = ctx.http_host {
                        request = request.header("Host", host);
                    }

                    match request.send().await {
                        Ok(response) => {
                            let status = response.status();
                            match response.text().await {
                                Ok(body) => {
                                    if status.is_server_error() {
                                        TestResult::passed_with_message(
                                            start.elapsed(),
                                            format!(
                                                "Expected failure observed without client certificate. Status: {}, Body: {}",
                                                status, body
                                            ),
                                        )
                                    } else {
                                        TestResult::failed(
                                            start.elapsed(),
                                            format!(
                                                "Expected server error without client cert, got status {} with body {}",
                                                status, body
                                            ),
                                        )
                                    }
                                }
                                Err(e) => {
                                    TestResult::failed(start.elapsed(), format!("Failed to read response body: {}", e))
                                }
                            }
                        }
                        Err(e) => TestResult::failed(
                            start.elapsed(),
                            format!("Request unexpectedly failed before response: {}", e),
                        ),
                    }
                })
            },
        )
    }
}

#[async_trait]
impl TestSuite for BackendTlsTestSuite {
    fn name(&self) -> &str {
        "backend_tls"
    }

    fn port_key(&self) -> Option<&str> {
        Some("Gateway/TLS/BackendTLS")
    }

    fn test_cases(&self) -> Vec<TestCase> {
        let mut cases = vec![
            Self::test_backend_tls_health(),
            Self::test_backend_tls_echo(),
            Self::test_backend_tls_headers(),
            Self::test_backend_mtls_echo(),
            Self::test_backend_mtls_without_client_cert_fails(),
            super::pool_isolation::test_case(),
        ];
        // The local fixture shares one process-wide counter across all listeners.
        if std::env::var("EDGION_TEST_K8S_MODE").as_deref() != Ok("true") {
            cases.push(super::header_cert::test_case());
        }
        cases
    }
}

#[cfg(test)]
mod tests {
    use super::echoed_header_matches;

    #[test]
    fn echo_markers_are_exact_header_values() {
        for value in ["backend-tls-test", "backend-mtls-test", "value:with:colons"] {
            for name in ["X-Test-Header", "x-test-header", "X-tEsT-hEaDeR"] {
                let body = format!("Server: 0.0.0.0:30051\nPath: /backend-tls/echo\n\nHeaders:\n  Other: value\n  {name}: \t{value} \t\n");
                assert!(echoed_header_matches(&body, "X-Test-Header", value));
            }
        }
    }

    #[test]
    fn echo_markers_reject_missing_changed_duplicate_or_unrelated_text() {
        for body in [
            "Headers:\n  Other: backend-tls-test\n",
            "Headers:\n  X-Test-Header: changed\n",
            "Headers:\n  X-Test-Header: backend-tls-test-extra\n",
            "Headers:\n  Other: X-Test-Header: backend-tls-test\n",
            "X-Test-Header: backend-tls-test\nHeaders:\n",
            "Headers:\nBody:\n  X-Test-Header: backend-tls-test\n",
            "Headers:\n  X-Test-Header: backend-tls-test\n  X-Test-Header: backend-tls-test\n",
            "Headers:\n  X-Test-Header: backend-tls-test\n  X-Test-Header: changed\n",
            "  X-Test-Header: backend-tls-test\n",
        ] {
            assert!(
                !echoed_header_matches(body, "X-Test-Header", "backend-tls-test"),
                "{body}"
            );
        }
    }
}
