//! ForwardAuth plugin implementation
//!
//! Sends execution-time request context (headers, method, path, query, etc.) to an
//! external authentication service and decides whether to allow or deny the request
//! based on the auth service's response status code.
//!
//! This is a classic API Gateway authentication pattern, comparable to:
//! - **Traefik**: `forwardAuth` middleware
//! - **nginx**: `auth_request` module
//! - **Kong**: `forward-auth` plugin
//! - **APISIX**: `forward-auth` plugin
//!
//! ## Flow
//!
//! 1. Build auth request with current request metadata (all eligible headers by default)
//! 2. Inject X-Forwarded-Host/Uri/Method/Query so the auth service has full context
//! 3. Send to external auth service via the shared outbound engine
//! 4. If auth service returns 2xx → clear every `upstream_headers` name, copy the returned
//!    values, forward to upstream (a mutation failure denies with a fixed 403)
//! 5. If auth service returns non-2xx → copy `client_headers` + body to client
//! 6. If auth service is unreachable → return `status_on_error`
//!
//! ## Configuration Examples
//!
//! ### Basic: forward all headers
//! ```yaml
//! type: ForwardAuth
//! config:
//!   target:
//!     name: auth-service
//!     port: 8080
//!   decision:
//!     upstreamHeaders:
//!       - X-User-ID
//!       - X-User-Role
//! ```
//!
//! ### Selective: forward specific headers only
//! ```yaml
//! type: ForwardAuth
//! config:
//!   target:
//!     name: auth-service
//!     port: 8443
//!   tls:
//!     verify: true
//!   timeoutMs: 5000
//!   request:
//!     headers:
//!       forwardAll: false
//!       origin:
//!         - name: Authorization
//!         - name: Cookie
//!   statusOnError: 503
//!   decision:
//!     upstreamHeaders:
//!       - X-User-ID
//!     clientHeaders:
//!       - WWW-Authenticate
//! ```

use crate::request_body::BodyReadError;
use async_trait::async_trait;
use bytes::Bytes;
use pingora_http::ResponseHeader;
use std::collections::HashSet;
use std::sync::Arc;

use crate::plugins::http::common::auth_common::{
    apply_auth_failure_delay, remove_request_headers, CREDENTIAL_REMOVAL_FAILED, IDENTITY_HEADER_REJECTED,
};
use crate::plugins::http::common::http_client::connection_option_tokens;
use crate::plugins::http::common::outbound::call::{outbound_call_with_body, OutboundResponse};
use crate::plugins::http::common::outbound::client::{ManagedOutboundClient, PreparedManagedHttp, PreparedRouteAuth};
use crate::plugins::runtime::log::la;
use crate::plugins::runtime::{
    DyeOutcome, PluginLog, PluginSession, PluginSessionHeaderExt, PluginSessionResult, RequestFilter,
};
use edgion_resources::filters::PluginRunningResult;
use edgion_resources::resources::common::success::SuccessOutcome;
use edgion_resources::resources::edgion_plugins::{ForwardAuthConfig, ForwardAuthDecision};
use edgion_resources::response_header_policy::is_protected_response_header;

/// Maximum bytes of the auth service error body to buffer and return to the client.
///
/// The shared outbound engine enforces `conn.max_response_bytes`; this constant
/// serves as the gateway-wide global cap for forward-auth responses.
const FORWARD_AUTH_GLOBAL_MAX_BYTES: usize = 1024 * 1024; // 1 MiB

pub struct ForwardAuth {
    /// Compiled outbound client: target, TLS, timeout, retry, health, rate limit.
    /// Wrapped in `Arc` so that when the plugin is replaced on hot-reload, the old
    /// client's `Drop` impl aborts the active-health background task.
    client: Arc<ManagedOutboundClient>,
    /// HTTP status code to return when the auth service is unreachable.
    /// Sourced from the shared `ExternalHttpConnection.status_on_error` at
    /// construction time.
    status_on_error: u16,
    /// Decision phase: header propagation, error status, and timing.
    decision: ForwardAuthDecision,
    forward_body: bool,
}

impl ForwardAuth {
    /// Describe the request at authorization time, independently of the auth hop.
    /// The shared outbound engine inserts these after ordinary configured headers.
    fn context_headers(session: &dyn PluginSession) -> [(&'static str, &str); 4] {
        [
            ("X-Forwarded-Host", session.request_authority().unwrap_or_default()),
            ("X-Forwarded-Uri", session.get_wire_path()),
            ("X-Forwarded-Method", session.get_method()),
            ("X-Forwarded-Query", session.request_query().unwrap_or_default()),
        ]
    }

    /// Construct only from the same actual Route field that prepared the client.
    pub(crate) fn from_route(input: &PreparedRouteAuth<'_>) -> Result<Self, String> {
        let config = input.config();
        if let Some(error) = config.validation_error() {
            return Err(error);
        }
        Ok(Self::from_client(config, input.build_client()?))
    }

    pub(crate) fn from_owned(input: &PreparedManagedHttp<'_>) -> Result<Self, String> {
        let edgion_resources::resources::edgion_plugins::EdgionPlugin::ForwardAuth(config) = input.plugin() else {
            return Err("owning ForwardAuth configuration required".into());
        };
        if let Some(error) = config.validation_error() {
            return Err(error);
        }
        Ok(Self::from_client(config, input.build_client()?))
    }

    fn from_client(config: &ForwardAuthConfig, client: ManagedOutboundClient) -> Self {
        let mut decision = config.decision.clone();
        let mut seen = HashSet::new();
        decision
            .client_headers
            .retain(|name| seen.insert(name.to_ascii_lowercase()));
        ForwardAuth {
            client: Arc::new(client),
            status_on_error: config.conn.status_on_error,
            decision,
            forward_body: config.forward_body,
        }
    }

    /// Write an error response directly to the client and return `ErrTerminateRequest`.
    ///
    /// Sets the caller-provided `Content-Type` when present and `Connection: close`,
    /// then copies configured `client_headers` from the auth service response.
    async fn send_error_response(
        &self,
        session: &mut dyn PluginSession,
        plugin_log: &mut PluginLog,
        status: u16,
        body: Bytes,
        content_type: Option<&str>,
        forwarded_headers: Option<&reqwest::header::HeaderMap>,
    ) -> PluginRunningResult {
        let Ok(mut resp) = ResponseHeader::build(status, None) else {
            return PluginRunningResult::ErrTerminateRequest;
        };

        // Received connection nominations belong to the auth exchange, including
        // those in repeated field lines. An opaque nominator makes copying any
        // received field unsafe; the bounded denial body can still be relayed.
        let mut nominated = Vec::new();
        let mut invalid_connection = false;
        if let Some(headers) = forwarded_headers {
            for value in headers.get_all(http::header::CONNECTION) {
                match value.to_str() {
                    Ok(value) => {
                        let mut listed: Vec<&str> = Vec::new();
                        for token in connection_option_tokens(value) {
                            if !listed.iter().any(|name| name.eq_ignore_ascii_case(token)) {
                                listed.push(token);
                            }
                        }
                        nominated.extend(listed);
                    }
                    Err(_) => invalid_connection = true,
                }
            }
        }
        if invalid_connection {
            plugin_log.push_err("invalid auth Connection header");
        }
        let can_copy = |name: &str| {
            !invalid_connection
                && !is_protected_response_header(name)
                && !nominated.iter().any(|listed| listed.eq_ignore_ascii_case(name))
        };
        if let Some(content_type) = content_type.filter(|_| can_copy("content-type")) {
            let _ = resp.insert_header("Content-Type", content_type);
        }
        let _ = resp.insert_header("Connection", "close");

        // Add configured client_headers from the auth service response in
        // config order. The first retained value replaces any existing field,
        // and later values remain separate response field lines.
        if let Some(auth_headers) = forwarded_headers {
            for name in &self.decision.client_headers {
                if !can_copy(name) {
                    continue;
                }
                let mut inserted = false;
                for value in auth_headers
                    .get_all(name.as_str())
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                {
                    // ResponseHeader's borrowed-name conversion is restricted
                    // to static strings; keep the configured name owned at the
                    // insertion boundary while borrowing the auth value.
                    let result = if inserted {
                        resp.append_header(name.clone(), value).map(|_| ())
                    } else {
                        resp.insert_header(name.clone(), value)
                    };
                    if result.is_err() {
                        plugin_log.push_err("invalid response header");
                    } else {
                        inserted = true;
                    }
                }
            }
        }

        let _ = session.write_response_header(Box::new(resp), false).await;
        let _ = session.write_response_body(Some(body), true).await;
        session.shutdown().await;
        PluginRunningResult::ErrTerminateRequest
    }

    /// Remove every configured upstream header, then copy the values the
    /// authorizer returned for those names byte-for-byte (including UTF-8).
    fn apply_upstream_headers(
        &self,
        session: &mut dyn PluginSession,
        auth_headers: &reqwest::header::HeaderMap,
    ) -> PluginSessionResult<()> {
        remove_request_headers(session, &self.decision.upstream_headers)?;
        for header_name in &self.decision.upstream_headers {
            if let Some(value) = auth_headers.get(header_name.as_str()) {
                session.set_request_header_value(header_name, value.clone())?;
            }
        }
        Ok(())
    }

    /// Deny a request whose upstream identity headers or hidden credential
    /// could not be mutated. The response is a fixed plugin-owned 403: the
    /// authorizer's success body and `clientHeaders` are never relayed.
    async fn deny_header_mutation(
        &self,
        session: &mut dyn PluginSession,
        plugin_log: &mut PluginLog,
        tag: &'static str,
    ) -> PluginRunningResult {
        crate::plugins::http::common::auth_common::note_auth_header_mutation_failure(session, plugin_log, tag);
        apply_auth_failure_delay(self.decision.auth_failure_delay_ms).await;
        self.send_error_response(
            session,
            plugin_log,
            http::StatusCode::FORBIDDEN.as_u16(),
            Bytes::from_static(b"Forbidden"),
            Some("text/plain"),
            None,
        )
        .await
    }

    async fn handle_outbound_response(
        &self,
        session: &mut dyn PluginSession,
        plugin_log: &mut PluginLog,
        response: OutboundResponse,
    ) -> PluginRunningResult {
        let outcome = self.client.classify_detail(&response);
        if outcome == SuccessOutcome::Success {
            // Optionally strip the client credential first, so an `Authorization`
            // the authorizer returns through `upstreamHeaders` is still forwarded.
            if self.decision.hide_credentials && session.remove_request_header("authorization").is_err() {
                return self
                    .deny_header_mutation(session, plugin_log, CREDENTIAL_REMOVAL_FAILED)
                    .await;
            }
            // Auth passed: configured upstream headers are plugin-owned outputs.
            // Clear every configured name first, so a client-sent copy never
            // survives when the authorizer omits it.
            if self.apply_upstream_headers(session, &response.headers).is_err() {
                return self
                    .deny_header_mutation(session, plugin_log, IDENTITY_HEADER_REJECTED)
                    .await;
            }
            plugin_log.push_fmt("auth pass {}", la![response.status]);
            return PluginRunningResult::GoodNext;
        }

        // `StatusFail` is a genuine non-2xx from the auth service: relay it
        // unchanged. `BodyFail` means the auth service answered with an
        // otherwise-accepted status (e.g. 200) but the `success.body`
        // predicate rejected it — relaying that status verbatim would tell
        // the client "200 OK" for a denied request, so force 403 instead.
        let client_status = if outcome == SuccessOutcome::BodyFail {
            http::StatusCode::FORBIDDEN.as_u16()
        } else {
            response.status
        };

        plugin_log.push_fmt(
            "auth deny upstream_status={} client_status={} reason={}",
            la![
                response.status,
                client_status,
                if outcome == SuccessOutcome::BodyFail {
                    "body_predicate_failed"
                } else {
                    "status_rejected"
                }
            ],
        );
        // Apply anti-brute-force delay before responding to the client.
        apply_auth_failure_delay(self.decision.auth_failure_delay_ms).await;

        let OutboundResponse { headers, body, .. } = response;
        let content_type = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        self.send_error_response(session, plugin_log, client_status, body, content_type, Some(&headers))
            .await
    }
}

#[async_trait]
impl RequestFilter for ForwardAuth {
    fn name(&self) -> &str {
        "ForwardAuth"
    }

    async fn run_request(&self, session: &mut dyn PluginSession, plugin_log: &mut PluginLog) -> PluginRunningResult {
        let body = if self.forward_body {
            match session.read_request_body(None).await {
                Ok(body) => Some(body),
                Err(BodyReadError::CapacityExceeded) => {
                    session.record_error(edgion_resources::EdgionErrorCode::BodyCaptureCapacityExceeded);
                    plugin_log.push_err("body-capacity-exhausted");
                    return PluginRunningResult::ErrResponse {
                        status: 503,
                        body: None,
                    };
                }
                Err(_) => {
                    session.record_error(edgion_resources::EdgionErrorCode::BodyReadAborted);
                    plugin_log.push_err("forward auth body unavailable");
                    return PluginRunningResult::ErrResponse {
                        status: 500,
                        body: None,
                    };
                }
            }
        } else {
            None
        };

        // Read current context after earlier rewrites. Auth-hop method/path defaults
        // separately use entry identity; they do not determine these metadata values.
        let extra_headers = Self::context_headers(session);

        // Call the shared outbound engine:
        //   health gate → rate gate → compile+build request → retry loop →
        //   passive-health tracking → response-size cap →
        //   Ok(OutboundResponse) for any completed HTTP exchange.
        let mut diagnostics = crate::plugins::http::common::outbound::request::OutboundRequestDiagnostics::default();
        let result = outbound_call_with_body(
            &self.client,
            session,
            None,
            FORWARD_AUTH_GLOBAL_MAX_BYTES,
            &extra_headers,
            body,
            &mut diagnostics,
        )
        .await;
        diagnostics.emit(plugin_log);
        let Ok(resp) = result else {
            // Transport-level failure: connection refused, DNS, timeout, rate/health gate.
            // Surface in access-log diagnostics for gateway-level visibility; PluginLog
            // captures the per-request plugin-side detail.
            session.record_error(edgion_resources::EdgionErrorCode::ForwardAuthServiceUnreachable);
            plugin_log.push_err("upstream unreachable");
            // Record BEFORE `send_error_response`'s self-write
            // (`write_response_header`) so the queued dye header op is
            // drained by that write.
            session.record_outcome(DyeOutcome::FailClose, "auth-server-unreachable");
            return self
                .send_error_response(
                    session,
                    plugin_log,
                    self.status_on_error,
                    Bytes::from_static(b"{\"message\":\"Auth service unavailable\"}"),
                    Some("application/json"),
                    None,
                )
                .await;
        };
        self.handle_outbound_response(session, plugin_log, resp).await
    }
}

// ============================================================
// Tests
// ============================================================

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/forward_auth/plugin_test.rs"]
mod tests;
