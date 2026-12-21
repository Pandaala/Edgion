//! Header Cert Auth plugin configuration.
//!
//! Supports two certificate source modes:
//! - Header: extract client certificate from HTTP header (for CDN/LB terminated TLS)
//! - Connection: reuse client certificate info from mTLS handshake context

use k8s_openapi::api::core::v1::Secret;

crate::redact::impl_redacted_debug!(HeaderCertAuthConfig);
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::resources::edgion_plugins::auth_realm::is_reserved_auth_output_header;
use crate::resources::edgion_plugins::ip_reference_set::IpReferenceSet;
use crate::resources::gateway::SecretObjectReference;

/// Certificate source mode.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default, PartialEq, Eq)]
pub enum CertSourceMode {
    /// Read certificate from configured HTTP header.
    #[default]
    Header,
    /// Read certificate metadata from mTLS connection context.
    Connection,
}

/// How to handle the configured certificate header on an authenticated request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, Default, PartialEq, Eq)]
pub enum CertForwardPolicy {
    #[default]
    Sanitize,
    ForwardOnly,
    SanitizeSet,
}

/// Certificate header encoding format.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum CertHeaderFormat {
    /// Base64 body of PEM certificate without BEGIN/END delimiters.
    #[default]
    Base64Encoded,
    /// URL-encoded full PEM certificate.
    UrlEncoded,
}

/// Consumer identity mapping strategy.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ConsumerBy {
    /// Use first SAN, fallback to CN.
    #[default]
    SanOrCn,
    /// Use CN only.
    Cn,
    /// Use certificate SHA-256 fingerprint.
    Fingerprint,
}

/// Upstream header names set after authentication.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamHeaderConfig {
    /// Header for resolved consumer identity.
    #[serde(default = "default_consumer_header")]
    pub consumer_header: String,
    /// Header for certificate subject DN.
    #[serde(default = "default_dn_header")]
    pub dn_header: String,
    /// Header for first SAN value.
    #[serde(default = "default_san_header")]
    pub san_header: String,
    /// Header for SHA-256 fingerprint.
    #[serde(default = "default_fingerprint_header")]
    pub fingerprint_header: String,
}

/// Header Cert Auth plugin configuration.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HeaderCertAuthConfig {
    // === Certificate source ===
    /// Certificate source mode.
    #[serde(default)]
    pub mode: CertSourceMode,

    /// Trusted TLS terminators. Required in Header mode.
    #[serde(flatten, with = "trusted_refs")]
    #[schemars(with = "trusted_refs::Wire")]
    pub trusted: IpReferenceSet,
    /// Header name carrying the client certificate.
    #[serde(default = "default_cert_header_name")]
    pub certificate_header_name: String,
    /// Encoding format for certificate header value.
    #[serde(default)]
    pub certificate_header_format: CertHeaderFormat,
    /// Anonymous requests always sanitize this header.
    #[serde(default)]
    pub forward_policy: CertForwardPolicy,

    /// Require verified TLS and a configured client identity on every upstream attempt.
    #[serde(default)]
    pub require_backend_mtls: bool,

    // === Header mode CA verification ===
    /// CA Secret references for Header mode certificate verification.
    ///
    /// All certs in the referenced secrets are loaded as direct trust anchors.
    /// Include both root and intermediate CA certs if the leaf is signed by an intermediate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ca_secret_refs: Vec<SecretObjectReference>,

    // === Identity mapping ===
    /// Skip consumer mapping and pass cert DN/SAN directly.
    #[serde(default)]
    pub skip_consumer_lookup: bool,
    /// Strategy for consumer identity resolution.
    #[serde(default)]
    pub consumer_by: ConsumerBy,
    /// Header names for upstream identity propagation.
    #[serde(default)]
    pub upstream_headers: UpstreamHeaderConfig,

    // === Failure handling ===
    /// Allow request as anonymous when authentication fails.
    #[serde(default)]
    pub allow_anonymous: bool,
    /// Authentication failure HTTP status code.
    #[serde(default = "default_error_status")]
    pub error_status: u16,
    /// Authentication failure message.
    #[serde(default = "default_error_message")]
    pub error_message: String,
    /// Extra wait before an authentication failure response, in milliseconds. Zero disables it.
    #[serde(default)]
    #[schemars(range(max = super::MAX_AUTH_FAILURE_DELAY_MS))]
    pub auth_failure_delay_ms: u64,

    // === Runtime fields (controller populated) ===
    /// Resolved CA secrets for Header mode verification.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::redact::redact_opt::serialize"
    )]
    #[schemars(skip)]
    pub resolved_ca_secrets: Option<Vec<Secret>>,
}

// Keep the RealIp wire spelling and preserve invalidity through conf_sync.
// Unknown input (including the removed hideCredentials switch) never survives as payload.
mod trusted_refs {
    use super::*;
    use crate::resources::edgion_config_data::EdgionConfigDataRef;
    use crate::resources::edgion_plugins::ip_reference_set::IpReadResolution;
    use serde::de::IgnoredAny;
    use serde::ser::SerializeMap;
    use std::collections::HashMap;

    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "camelCase")]
    pub(super) struct Wire {
        #[serde(default)]
        trusted_ip_refs: Vec<EdgionConfigDataRef>,
        #[serde(default)]
        #[schemars(skip)]
        invalid_input: bool,
        #[serde(default)]
        #[schemars(skip)]
        resolved_refs: Option<Box<IpReadResolution>>,
        #[serde(flatten)]
        #[schemars(skip)]
        rejected: HashMap<String, IgnoredAny>,
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<IpReferenceSet, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        Ok(IpReferenceSet {
            ip_refs: wire.trusted_ip_refs,
            invalid_input: wire.invalid_input || !wire.rejected.is_empty(),
            resolved_refs: wire.resolved_refs,
        })
    }

    pub(super) fn serialize<S: serde::Serializer>(trusted: &IpReferenceSet, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if !trusted.ip_refs.is_empty() {
            map.serialize_entry("trustedIpRefs", &trusted.ip_refs)?;
        }
        if trusted.invalid_input {
            map.serialize_entry("invalidInput", &true)?;
        }
        if let Some(resolution) = &trusted.resolved_refs {
            map.serialize_entry("resolvedRefs", resolution)?;
        }
        map.end()
    }
}
fn default_cert_header_name() -> String {
    "X-Client-Cert".to_string()
}
fn default_error_status() -> u16 {
    401
}
fn default_error_message() -> String {
    "TLS certificate failed verification".to_string()
}
fn default_consumer_header() -> String {
    "X-Consumer-Username".to_string()
}
fn default_dn_header() -> String {
    "X-Client-Cert-Dn".to_string()
}
fn default_san_header() -> String {
    "X-Client-Cert-San".to_string()
}
fn default_fingerprint_header() -> String {
    "X-Client-Cert-Fingerprint".to_string()
}

impl Default for UpstreamHeaderConfig {
    fn default() -> Self {
        Self {
            consumer_header: default_consumer_header(),
            dn_header: default_dn_header(),
            san_header: default_san_header(),
            fingerprint_header: default_fingerprint_header(),
        }
    }
}

impl Default for HeaderCertAuthConfig {
    fn default() -> Self {
        Self {
            mode: CertSourceMode::Header,
            certificate_header_name: default_cert_header_name(),
            certificate_header_format: CertHeaderFormat::Base64Encoded,
            trusted: IpReferenceSet::default(),
            forward_policy: CertForwardPolicy::Sanitize,
            require_backend_mtls: false,
            ca_secret_refs: Vec::new(),
            skip_consumer_lookup: false,
            consumer_by: ConsumerBy::SanOrCn,
            upstream_headers: UpstreamHeaderConfig::default(),
            allow_anonymous: false,
            error_status: default_error_status(),
            error_message: default_error_message(),
            auth_failure_delay_ms: 0,
            resolved_ca_secrets: None,
        }
    }
}

impl HeaderCertAuthConfig {
    pub fn detect_validation_error(&self) -> Option<String> {
        if let Err(error) = super::validate_auth_failure_delay(self.auth_failure_delay_ms) {
            return Some(error.to_owned());
        }
        // Final proxy, trace and mirror writers own these names after request filters run.
        fn gateway_owned(name: &str) -> bool {
            [
                crate::gwapi_types::REGION_HOP_HEADER,
                "x-forwarded-for",
                "x-mirror",
                "traceparent",
                "tracestate",
                "x-trace-id",
                "grpc-timeout",
            ]
            .iter()
            .any(|reserved| name.eq_ignore_ascii_case(reserved))
        }

        fn has_control_chars(s: &str) -> bool {
            s.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0')
        }

        if !(400..=599).contains(&self.error_status) {
            return Some("errorStatus must be within 400..=599".to_string());
        }
        if self.error_message.trim().is_empty() {
            return Some("errorMessage cannot be empty".to_string());
        }
        if self.certificate_header_name.trim().is_empty() {
            return Some("certificateHeaderName cannot be empty".to_string());
        }
        if has_control_chars(&self.certificate_header_name) {
            return Some("certificateHeaderName contains invalid control characters".to_string());
        }
        if self.upstream_headers.consumer_header.trim().is_empty()
            || self.upstream_headers.dn_header.trim().is_empty()
            || self.upstream_headers.san_header.trim().is_empty()
            || self.upstream_headers.fingerprint_header.trim().is_empty()
        {
            return Some("upstreamHeaders entries cannot be empty".to_string());
        }
        for name in [
            &self.upstream_headers.consumer_header,
            &self.upstream_headers.dn_header,
            &self.upstream_headers.san_header,
            &self.upstream_headers.fingerprint_header,
        ] {
            if has_control_chars(name) {
                return Some("upstreamHeaders entries contain invalid control characters".to_string());
            }
        }
        if self.certificate_header_name.len() > crate::gwapi_types::HEADER_NAME_MAX_LEN as usize
            || !crate::gwapi_types::is_valid_header_token(&self.certificate_header_name)
        {
            return Some("certificateHeaderName must be a valid HTTP header name".to_string());
        }
        if gateway_owned(&self.certificate_header_name) {
            return Some("certificateHeaderName cannot use a gateway-managed header".into());
        }
        if is_reserved_auth_output_header(&self.certificate_header_name)
            || crate::gwapi_types::is_http_hop_by_hop_header_name(&self.certificate_header_name)
        {
            return Some("certificateHeaderName cannot be Host or a framing/hop-by-hop header".into());
        }
        for (field, name) in [
            ("consumerHeader", &self.upstream_headers.consumer_header),
            ("dnHeader", &self.upstream_headers.dn_header),
            ("sanHeader", &self.upstream_headers.san_header),
            ("fingerprintHeader", &self.upstream_headers.fingerprint_header),
        ] {
            if name.len() > crate::gwapi_types::HEADER_NAME_MAX_LEN as usize
                || !crate::gwapi_types::is_valid_header_token(name)
            {
                return Some(format!("upstreamHeaders.{field} must be a valid HTTP header name"));
            }
            if gateway_owned(name) {
                return Some(format!("upstreamHeaders.{field} cannot use a gateway-managed header"));
            }
            if is_reserved_auth_output_header(name) || crate::gwapi_types::is_http_hop_by_hop_header_name(name) {
                return Some(format!(
                    "upstreamHeaders.{field} cannot be Host or a framing/hop-by-hop header"
                ));
            }
        }
        if self.trusted.invalid_input {
            return Some("Unknown HeaderCertAuth fields are not supported; use trustedIpRefs and forwardPolicy".into());
        }
        let headers = &self.upstream_headers;
        let aliases = |name: &str| self.certificate_header_name.eq_ignore_ascii_case(name);
        if aliases(&headers.fingerprint_header)
            || ((!self.skip_consumer_lookup || self.allow_anonymous) && aliases(&headers.consumer_header))
            || (self.skip_consumer_lookup && (aliases(&headers.dn_header) || aliases(&headers.san_header)))
            || aliases("X-Anonymous-Consumer")
        {
            return Some("certificateHeaderName must differ from active identity headers".into());
        }
        if self.mode == CertSourceMode::Header {
            let has_ca_refs = !self.ca_secret_refs.is_empty();
            let has_resolved = self.resolved_ca_secrets.as_ref().is_some_and(|v| !v.is_empty());
            if !has_ca_refs && !has_resolved {
                return Some("Header mode requires caSecretRefs (or resolvedCaSecrets)".to_string());
            }
            if self.trusted.validate().is_err() {
                return Some("Header mode requires nonempty valid trustedIpRefs".into());
            }
            if self.forward_policy == CertForwardPolicy::SanitizeSet {
                return Some("SanitizeSet requires Connection mode".into());
            }
        } else if self.forward_policy == CertForwardPolicy::ForwardOnly {
            return Some("ForwardOnly requires Header mode".into());
        } else if !self.trusted.ip_refs.is_empty() {
            return Some("trustedIpRefs is only supported in Header mode".into());
        }
        None
    }
}

use crate::resources::edgion_plugins::PluginValidation;

impl PluginValidation for HeaderCertAuthConfig {
    fn validation_error(&self) -> Option<String> {
        self.detect_validation_error()
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/resources/edgion_plugins/plugin_configs/header_cert_auth_test.rs"]
mod tests;
