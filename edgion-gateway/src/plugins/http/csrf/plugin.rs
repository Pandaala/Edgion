//! CSRF (Cross-Site Request Forgery) protection plugin implementation
//!
//! This plugin protects against CSRF attacks by:
//! 1. Issuing a response cookie on safe requests without a valid token
//! 2. Validating tokens in requests (Request stage)
//!
//! ## Protection Mechanism:
//! - Safe methods (GET, HEAD, OPTIONS) skip CSRF validation
//! - Unsafe methods (POST, PUT, DELETE, etc.) require valid CSRF token
//! - Token must be present in both request header and cookie
//! - Token must match and have valid signature (stateless)

use async_trait::async_trait;
use bytes::Bytes;
use cookie::time::Duration;
use cookie::{CookieBuilder, SameSite};

use crate::plugins::runtime::{PluginLog, PluginSession, PluginSessionHeaderExt, RequestFilter};
use edgion_resources::filters::PluginRunningResult;
use edgion_resources::resources::edgion_plugins::{CsrfConfig, PluginValidation};

use super::origin::OriginPolicy;
use super::token::CsrfToken;

const SAFE_METHODS: &[&str] = &["GET", "HEAD", "OPTIONS"];

pub struct Csrf {
    token_name: String,
    expires: i64,
    cookie_secure: bool,
    key: String,
    origin_policy: Option<OriginPolicy>,
}

impl Csrf {
    /// Create a new CSRF plugin from configuration
    pub fn try_new(config: &CsrfConfig) -> Option<Self> {
        if config.validation_error().is_some() {
            return None;
        }
        Some(Csrf {
            token_name: config.name.clone(),
            expires: config.expires,
            cookie_secure: config.cookie_secure,
            key: config.resolved_key.as_ref().filter(|k| !k.is_empty())?.clone(),
            origin_policy: match &config.origin_policy {
                Some(policy) => Some(OriginPolicy::compile(policy)?),
                None => None,
            },
        })
    }

    fn valid_token(&self, encoded: &str) -> bool {
        CsrfToken::decode(encoded).is_ok_and(|token| token.verify(&self.key, self.expires))
    }

    /// Generate and set CSRF token cookie in response.
    fn set_csrf_cookie(&self, session: &mut dyn PluginSession, plugin_log: &mut PluginLog) {
        let token = CsrfToken::generate(&self.key);
        match token.encode() {
            Ok(encoded_token) => {
                // Note: http_only is often FALSE for CSRF tokens in double-submit patterns
                // because the JS client needs to read it to populate the header.
                // Secure defaults to true; operators terminating TLS upstream (plain HTTP
                // to the gateway) set cookie_secure=false so browsers keep returning it.
                let cookie = CookieBuilder::new(&self.token_name, &encoded_token)
                    .path("/")
                    .secure(self.cookie_secure)
                    .same_site(SameSite::Lax) // Lax provides reasonable balance for CSRF
                    .max_age(Duration::seconds(self.expires))
                    .http_only(false) // Intentionally false so JS can read to set header
                    .build();

                // Append, not set: Set-Cookie is a multi-value header (RFC 6265 §3 /
                // RFC 7230 §3.2.2 list-syntax exception). insert_header would replace
                // every upstream/other-plugin Set-Cookie; append_header preserves them.
                if let Err(_e) = session.append_response_header("Set-Cookie", &cookie.to_string()) {
                    plugin_log.push("Token set failed");
                } else {
                    plugin_log.push("Token set");
                }
            }
            Err(_e) => {
                plugin_log.push("Token encode failed");
            }
        }
    }
}

#[async_trait]
impl RequestFilter for Csrf {
    fn name(&self) -> &str {
        "Csrf"
    }

    async fn run_request(&self, session: &mut dyn PluginSession, plugin_log: &mut PluginLog) -> PluginRunningResult {
        let method = session.get_method();

        // Rotating a valid cookie can invalidate a header already prepared by another tab.
        if SAFE_METHODS.contains(&method) {
            plugin_log.push("Skip safe method");
            if !session
                .get_cookie_ref(&self.token_name)
                .is_some_and(|value| self.valid_token(value))
            {
                self.set_csrf_cookie(session, plugin_log);
            }
            return PluginRunningResult::GoodNext;
        }

        if let Some(policy) = &self.origin_policy {
            if !session
                .ctx()
                .csrf_origin
                .as_deref()
                .is_some_and(|evidence| policy.allows(evidence))
            {
                plugin_log.push_err("Origin denied");
                return PluginRunningResult::ErrResponse {
                    status: 403,
                    body: Some(Bytes::from_static(br#"{"error_msg":"invalid request origin"}"#)),
                };
            }
        }

        // 1. Get token from HEADER
        let Some(header_token) = session.header_str(&self.token_name).filter(|token| !token.is_empty()) else {
            plugin_log.push("Deny missing token");
            return PluginRunningResult::ErrResponse {
                status: 401,
                body: Some(Bytes::from_static(br#"{"error_msg":"no csrf token in headers"}"#)),
            };
        };

        // 2. Get token from COOKIE
        let Some(cookie_token) = session.get_cookie_ref(&self.token_name) else {
            plugin_log.push("Deny missing token");
            return PluginRunningResult::ErrResponse {
                status: 401,
                body: Some(Bytes::from_static(br#"{"error_msg":"no csrf cookie"}"#)),
            };
        };

        // 3. Tokens must MATCH (Double Submit Cookie Pattern)
        if header_token != cookie_token {
            plugin_log.push("Deny bad token");
            return PluginRunningResult::ErrResponse {
                status: 401,
                body: Some(Bytes::from_static(br#"{"error_msg":"csrf token mismatch"}"#)),
            };
        }

        // 4. Verify token SIGNATURE and EXPIRATION (Stateless checking)
        if self.valid_token(cookie_token) {
            plugin_log.push("OK");
            PluginRunningResult::GoodNext
        } else {
            plugin_log.push("Deny bad token");
            PluginRunningResult::ErrResponse {
                status: 401,
                body: Some(Bytes::from_static(
                    br#"{"error_msg":"Failed to verify the csrf token signature"}"#,
                )),
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/csrf/plugin_test.rs"]
mod tests;
