//! RequestRedirect filter implementation
//!
//! This filter redirects requests to another location.

use std::fmt::Write;

use async_trait::async_trait;
use pingora_http::ResponseHeader;

use crate::plugins::runtime::log::{la, PluginLog};
use crate::plugins::runtime::traits::{PluginSession, PluginSessionHeaderExt, RequestFilter};
use crate::util::net::host_without_port;
use edgion_resources::filters::PluginRunningResult;
use edgion_resources::resources::{
    HTTPRequestRedirectFilter, PreparedPathModifier, PreparedRedirectScheme, PreparedRequestRedirect,
    RequestTransformViolation,
};

use super::path_modifier::{prefix_replacement_parts, prefix_source};

fn default_port_for_scheme(scheme: &str) -> u16 {
    match scheme {
        "https" => 443,
        _ => 80,
    }
}

pub struct RequestRedirectFilter {
    config: PreparedRequestRedirect,
}

impl RequestRedirectFilter {
    pub fn try_new(config: &HTTPRequestRedirectFilter) -> Result<Self, RequestTransformViolation> {
        Ok(Self {
            config: config.prepare()?,
        })
    }

    /// Build redirect Location header value from config and request.
    ///
    /// Port omission follows RFC 7230 / Gateway API semantics:
    /// - HTTP  scheme default port is 80  → omit from Location
    /// - HTTPS scheme default port is 443 → omit from Location
    /// - Any other port is always included
    ///
    /// The original query string is preserved (appended as `?<query>` when
    /// non-empty), matching `URLRewriteFilter::rewritten_uri` and the route-level
    /// HTTP→HTTPS redirect; the Gateway API redirect filter has no query modifier,
    /// so the client's query must survive the redirect.
    fn build_location(
        &self,
        original_scheme: &str,
        original_host: Option<&str>,
        original_path: &str,
        original_query: Option<&str>,
        matched_path: Option<&str>,
        listener_port: u16,
    ) -> Option<String> {
        let scheme = self
            .config
            .scheme()
            .map(PreparedRedirectScheme::as_str)
            .unwrap_or(original_scheme);
        let hostname = self
            .config
            .hostname()
            .or_else(|| original_host.map(host_without_port).filter(|host| !host.is_empty()))?;

        let final_port: u16 = if let Some(port) = self.config.port() {
            port.get()
        } else if self.config.scheme().is_some() {
            // Scheme changed without explicit port → use new scheme's default
            default_port_for_scheme(scheme)
        } else {
            // No scheme change, no port override → preserve listener port
            listener_port
        };

        let include_port = final_port != default_port_for_scheme(scheme);
        let path = match self.config.path() {
            Some(PreparedPathModifier::ReplaceFullPath(replacement)) => [replacement.as_str(), "", ""],
            Some(PreparedPathModifier::ReplacePrefixMatch(replacement)) => {
                prefix_replacement_parts(original_path, matched_path?, replacement)
            }
            None => [original_path, "", ""],
        };
        let query = original_query.filter(|query| !query.is_empty());
        // A colon and at most five decimal digits cover every u16 port.
        let capacity = scheme.len()
            + 3
            + hostname.len()
            + path.iter().map(|part| part.len()).sum::<usize>()
            + if include_port { 6 } else { 0 }
            + query.map_or(0, |query| query.len() + 1);
        let mut location = String::with_capacity(capacity);
        location.push_str(scheme);
        location.push_str("://");
        location.push_str(hostname);
        if include_port {
            // Writing a u16 into a String is infallible.
            let _ = write!(location, ":{final_port}");
        }
        for part in path {
            location.push_str(part);
        }
        if let Some(query) = query {
            location.push('?');
            location.push_str(query);
        }
        Some(location)
    }
}

#[async_trait]
impl RequestFilter for RequestRedirectFilter {
    fn name(&self) -> &str {
        "RequestRedirect"
    }

    async fn run_request(&self, session: &mut dyn PluginSession, plugin_log: &mut PluginLog) -> PluginRunningResult {
        // Unknown transport state defaults to HTTPS so redirects never downgrade.
        let original_scheme = match session.downstream_is_tls() {
            Some(false) => "http",
            Some(true) | None => "https",
        };

        let location = {
            let original_host = session.request_authority();
            let original_path = if matches!(self.config.path(), Some(PreparedPathModifier::ReplacePrefixMatch(_))) {
                prefix_source(session)
            } else {
                std::borrow::Cow::Borrowed(session.get_wire_path())
            };
            let original_query = session.request_query();
            let listener_port = session.ctx().request_info.listener_port;
            let matched_path = session
                .executing_http_route_unit()
                .and_then(|unit| unit.matched_info.m.path.as_ref())
                .and_then(|path_match| {
                    (path_match.match_type.as_deref() == Some("PathPrefix"))
                        .then_some(path_match.value.as_deref())
                        .flatten()
                });

            self.build_location(
                original_scheme,
                original_host,
                &original_path,
                original_query,
                matched_path,
                listener_port,
            )
        };

        let Some(location) = location else {
            plugin_log.push_err("redirect authority or prefix context unavailable");
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        };

        let status = self.config.status_code();

        plugin_log.push_fmt("redirect {}", la![status.as_u16()]);

        let Ok(mut resp) = ResponseHeader::build(status, None) else {
            plugin_log.push_err("redirect response build failed");
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        };

        if resp.insert_header("Location", &location).is_err() {
            plugin_log.push_err("redirect location header failed");
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        }

        if resp.insert_header("Content-Length", "0").is_err() {
            plugin_log.push_err("redirect content length header failed");
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        }

        if session.write_response_header(Box::new(resp), true).await.is_err() {
            plugin_log.push_err("redirect response write failed");
            return PluginRunningResult::ErrResponse {
                status: 500,
                body: None,
            };
        }

        PluginRunningResult::ErrTerminateRequest
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/runtime/gateway_api_filters/request_redirect_test.rs"]
mod tests;
