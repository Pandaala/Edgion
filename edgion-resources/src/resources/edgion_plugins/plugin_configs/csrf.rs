use schemars::JsonSchema;

crate::redact::impl_redacted_debug!(CsrfConfig);
use serde::{Deserialize, Serialize};

use crate::gwapi_types::{is_valid_header_token, HEADER_NAME_MAX_LEN};
use crate::resources::gateway::SecretObjectReference;

/// Check unsafe requests against the public target and any additional origins.
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CsrfOriginPolicy {
    /// Exact HTTP(S) origins allowed in addition to the public target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_origins: Vec<String>,
    /// Require Origin or an absolute Referer even with same-origin Fetch Metadata.
    #[serde(default)]
    pub require_origin: bool,
}

/// Comparable origin shared by configuration validation and request enforcement.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CsrfOrigin {
    https: bool,
    host: Box<str>,
    port: u16,
}

impl CsrfOrigin {
    /// Parse a serialized origin, never a full URL with a path, query or fragment.
    pub fn parse(value: &str) -> Option<Self> {
        let (scheme, authority) = value.split_once("://")?;
        Self::from_parts(scheme, authority, None)
    }

    /// A separately supplied public port must agree with any explicit authority port.
    pub fn target(scheme: &str, host: &str, port: u16) -> Option<Self> {
        Self::from_parts(scheme, host, Some(port))
    }

    fn from_parts(scheme: &str, value: &str, public_port: Option<u16>) -> Option<Self> {
        let https = scheme.eq_ignore_ascii_case("https");
        if !https && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        let authority = crate::common::strict_header_authority(value)?;
        let explicit = authority.port_u16();
        let port = public_port.or(explicit).unwrap_or(if https { 443 } else { 80 });
        if port == 0 || explicit.is_some_and(|p| p != port) {
            return None;
        }
        let host = authority.host();
        let host = if let Some(ip) = host.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            format!("[{}]", ip.parse::<std::net::Ipv6Addr>().ok()?)
        } else {
            host.to_ascii_lowercase()
        };
        Some(Self {
            https,
            host: host.into_boxed_str(),
            port,
        })
    }
}

/// CSRF (Cross-Site Request Forgery) protection plugin configuration
///
/// This plugin protects against CSRF attacks by validating tokens in requests
/// and setting CSRF tokens in response cookies.
///
/// ## How it works:
/// 1. Safe requests issue a cookie if the existing token is missing or invalid.
/// 2. Other requests check the optional origin policy and require a matching signed token.
///
/// ## Usage Example:
/// ```yaml
/// csrf:
///   secretRef:
///     name: csrf-key
///   expires: 7200  # 2 hours
///   name: "apisix-csrf-token"
/// ```
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CsrfConfig {
    /// Reference to a K8s Secret whose `key` data entry holds the CSRF signing key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_ref: Option<SecretObjectReference>,

    /// Positive token expiration time in seconds (default: 7200 = 2 hours)
    #[serde(default = "default_expires")]
    pub expires: i64,

    /// HTTP-token name used in both cookie and header (default: "apisix-csrf-token")
    #[serde(default = "default_name")]
    pub name: String,

    /// Whether to set the `Secure` attribute on the CSRF cookie (default: true)
    #[serde(default = "default_cookie_secure")]
    pub cookie_secure: bool,

    /// Omit to keep token-only verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_policy: Option<CsrfOriginPolicy>,

    /// Resolved signing key (filled by controller from `secret_ref`; never from
    /// user YAML). Serialized to the gateway via conf_sync; hidden from CRD schema
    /// and redacted in admin output.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::redact::redact_opt::serialize"
    )]
    #[schemars(skip)]
    pub resolved_key: Option<String>,
}

fn default_expires() -> i64 {
    7200 // 2 hours
}

fn default_name() -> String {
    "apisix-csrf-token".to_string()
}

fn default_cookie_secure() -> bool {
    true
}

impl Default for CsrfConfig {
    fn default() -> Self {
        CsrfConfig {
            secret_ref: None,
            expires: default_expires(),
            name: default_name(),
            cookie_secure: default_cookie_secure(),
            origin_policy: None,
            resolved_key: None,
        }
    }
}

use crate::resources::edgion_plugins::PluginValidation;

impl PluginValidation for CsrfConfig {
    fn validation_error(&self) -> Option<String> {
        // Require a Secret reference OR an already-resolved key. Mirrors jwe_decrypt:
        // does NOT error in the secret_ref-present / resolved-absent window, so the
        // controller never rejects a CSRF plugin whose Secret hasn't resolved yet.
        // The gateway-only check that the key is actually present before the plugin
        // goes live lives in plugin_runtime.rs::plugin_validation_error.
        if self.secret_ref.is_none() && self.resolved_key.is_none() {
            return Some("CSRF config: 'secretRef' is required".to_string());
        }
        if self.expires <= 0 {
            return Some("CSRF config: 'expires' must be positive".to_string());
        }
        if self.name.len() > HEADER_NAME_MAX_LEN as usize || !is_valid_header_token(&self.name) {
            return Some("CSRF config: 'name' must be a valid HTTP token of at most 256 bytes".to_string());
        }
        if self.name.eq_ignore_ascii_case("cookie") {
            return Some("CSRF config: 'name' must not be 'cookie'".to_string());
        }
        if let Some(policy) = &self.origin_policy {
            if ["origin", "referer", "sec-fetch-site"]
                .iter()
                .any(|header| self.name.eq_ignore_ascii_case(header))
            {
                return Some("CSRF config: use a token header distinct from Origin, Referer and Sec-Fetch-Site".into());
            }
            for (index, value) in policy.additional_origins.iter().enumerate() {
                if CsrfOrigin::parse(value).is_none() {
                    return Some(format!(
                        "CSRF config: originPolicy.additionalOrigins[{index}] must be an exact HTTP(S) origin"
                    ));
                }
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/resources/edgion_plugins/plugin_configs/csrf_test.rs"]
mod tests;
