//! Header Cert Auth plugin implementation.
//!
//! Supports:
//! - `mode=Connection`: read mTLS client cert info from request context
//! - `mode=Header`: parse certificate from request header and verify with configured CA certs

use crate::plugins::http::common::auth_common::{set_sensitive_request_header, CERTIFICATE_HEADER_MUTATION_FAILED};
use crate::plugins::runtime::conditions::{
    ip_refs::{BoundIpPredicate, IpConditionCompiler},
    MatchState,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use percent_encoding::percent_decode_str;
use pingora_core::tls::x509::X509;
use std::borrow::Cow;
use std::sync::Arc;
use x509_parser::parse_x509_certificate;
use x509_parser::pem::Pem;

use crate::ctx::ClientCertInfo;
use crate::plugins::http::common::auth_common::{
    apply_auth_failure_delay, send_gateway_auth_error_response, PreparedAuthChallenge,
};
use crate::plugins::runtime::{PluginLog, PluginSession, RequestFilter};
use crate::tls::runtime::backend::cert_extractor::{extract_client_cert_info_from_cert, MAX_LEAF_DER};
use edgion_resources::filters::PluginRunningResult;
use edgion_resources::resources::edgion_plugins::{
    CertForwardPolicy, CertHeaderFormat, CertSourceMode, ConsumerBy, HeaderCertAuthConfig,
};
use edgion_resources::resources::refs::plugin_fields::BoundHeaderCertAuth;
use edgion_resources::EdgionErrorCode;

const MAX_CERT_HEADER: usize = 64 * 1024;

/// Pre-parsed CA entry kept in the trust pool.
///
/// `subject_der` is the DER-encoded `subject` Name, used for O(1) byte
/// comparison against a leaf's `issuer` Name on every request. `cert_der`
/// retains the full CA DER so that on issuer match we can parse it once and
/// hand the SPKI to `verify_signature`.
struct ParsedCa {
    subject_der: Vec<u8>,
    cert_der: Vec<u8>,
}

/// Header Cert Auth request plugin.
pub struct HeaderCertAuth {
    config: HeaderCertAuthConfig,
    auth_challenge: PreparedAuthChallenge,
    ca_pool: Vec<ParsedCa>,
    trusted: Option<Arc<BoundIpPredicate>>,
}

enum HeaderApplicationError {
    Identity(&'static str),
    Mutation,
}

impl HeaderCertAuth {
    /// Create plugin instance.
    pub(crate) fn new(field: &BoundHeaderCertAuth<'_>, ip: Option<&IpConditionCompiler<'_>>) -> Option<Self> {
        let config = field.config();
        if config.detect_validation_error().is_some() {
            return None;
        }
        let trusted = match config.mode {
            CertSourceMode::Header => Some(ip?.bind(&config.trusted)?),
            CertSourceMode::Connection => None,
        };
        let ca_pool = Self::load_ca_certs(field);
        let mut config = config.clone();
        config.resolved_ca_secrets = None;
        config.trusted = Default::default();
        Some(Self {
            config,
            ca_pool,
            trusted,
            auth_challenge: PreparedAuthChallenge::new("TLSCert", "edgion"),
        })
    }

    fn load_ca_certs(field: &BoundHeaderCertAuth<'_>) -> Vec<ParsedCa> {
        let plugin_namespace = field.owner_namespace();
        let mut raw_ders: Vec<Vec<u8>> = Vec::new();
        for pair in field.ca_materials() {
            if let Some(raw) = pair.material().and_then(Self::read_ca_pem_from_secret) {
                raw_ders.extend(Self::parse_ca_bundle_to_der(raw));
            }
        }

        // CA validity is checked only here at init; leaf validity is checked per-request.
        // Drop expired or unparseable CAs and extract subject DER for fast per-request matching.
        let mut pool: Vec<ParsedCa> = Vec::with_capacity(raw_ders.len());
        for cert_der in raw_ders {
            match parse_x509_certificate(&cert_der) {
                Ok((_, cert)) if cert.validity().is_valid() => {
                    let subject_der = cert.subject().as_raw().to_vec();
                    pool.push(ParsedCa { subject_der, cert_der });
                }
                Ok(_) => {
                    tracing::warn!(component = "header_cert_auth", namespace = %plugin_namespace, "Dropping expired CA cert from trust pool");
                }
                Err(_) => {
                    tracing::warn!(component = "header_cert_auth", namespace = %plugin_namespace, "Dropping unparseable CA cert DER from trust pool");
                }
            }
        }
        pool
    }

    fn read_ca_pem_from_secret(secret: &k8s_openapi::api::core::v1::Secret) -> Option<&[u8]> {
        if let Some(data) = &secret.data {
            if let Some(value) = data.get("ca.crt") {
                return Some(&value.0);
            }
        }
        if let Some(string_data) = &secret.string_data {
            if let Some(value) = string_data.get("ca.crt") {
                return Some(value.as_bytes());
            }
        }
        None
    }

    fn parse_ca_bundle_to_der(bundle: &[u8]) -> Vec<Vec<u8>> {
        let mut certs = Vec::new();
        for pem in Pem::iter_from_buffer(bundle).flatten() {
            if pem.label == "CERTIFICATE" && !pem.contents.is_empty() {
                certs.push(pem.contents);
            }
        }

        if certs.is_empty() {
            // Fallback: treat as single DER cert.
            if parse_x509_certificate(bundle).is_ok() {
                certs.push(bundle.to_vec());
            }
        }
        certs
    }

    fn get_identity<'a>(&self, cert_info: &'a ClientCertInfo) -> Option<&'a str> {
        match self.config.consumer_by {
            ConsumerBy::SanOrCn => cert_info.sans.first().map(String::as_str).or(cert_info.cn.as_deref()),
            ConsumerBy::Cn => cert_info.cn.as_deref(),
            ConsumerBy::Fingerprint => Some(cert_info.fingerprint.as_str()),
        }
    }

    /// A certificate value that is not valid header text (any control byte,
    /// including CR/LF/NUL) is never written: it is an invalid identity or a
    /// skipped field, not a header mutation failure.
    fn is_invalid_header_value(value: &str) -> bool {
        !crate::plugins::http::common::auth_common::is_header_text(value)
    }

    fn clear_identity_headers(&self, session: &mut dyn PluginSession) -> Result<(), HeaderApplicationError> {
        let headers = &self.config.upstream_headers;
        let names: &[&str] = if self.config.skip_consumer_lookup {
            &[&headers.dn_header, &headers.san_header, &headers.fingerprint_header]
        } else {
            &[&headers.consumer_header, &headers.fingerprint_header]
        };
        // Clear every active destination before any write, including aliased names.
        for name in names {
            session
                .remove_request_header(name)
                .map_err(|_| HeaderApplicationError::Mutation)?;
        }
        Ok(())
    }

    fn set_anonymous_headers(&self, session: &mut dyn PluginSession) -> Result<(), HeaderApplicationError> {
        set_sensitive_request_header(session, "X-Anonymous-Consumer", "true")
            .map_err(|_| HeaderApplicationError::Mutation)?;
        set_sensitive_request_header(session, &self.config.upstream_headers.consumer_header, "anonymous")
            .map_err(|_| HeaderApplicationError::Mutation)
    }

    /// Deny a failed identity-header or credential-hiding mutation with the
    /// configured authentication-failure response, never an anonymous fallback.
    async fn header_failure(&self, session: &mut dyn PluginSession, plugin_log: &mut PluginLog) -> PluginRunningResult {
        // Cleanup may have left the input intact. Protect it before the first await.
        session.protect_failed_certificate_header(&self.config.certificate_header_name);
        session.record_error(EdgionErrorCode::AuthHeaderMutationRejected);
        self.reject(session, plugin_log, CERTIFICATE_HEADER_MUTATION_FAILED)
            .await
    }

    fn apply_headers(
        &self,
        session: &mut dyn PluginSession,
        cert_info: &ClientCertInfo,
    ) -> Result<(), HeaderApplicationError> {
        if self.config.skip_consumer_lookup {
            if !Self::is_invalid_header_value(&cert_info.subject) {
                set_sensitive_request_header(session, &self.config.upstream_headers.dn_header, &cert_info.subject)
                    .map_err(|_| HeaderApplicationError::Mutation)?;
            }
            if let Some(san) = cert_info.sans.first() {
                if !Self::is_invalid_header_value(san) {
                    set_sensitive_request_header(session, &self.config.upstream_headers.san_header, san)
                        .map_err(|_| HeaderApplicationError::Mutation)?;
                }
            }
        } else {
            let identity = self
                .get_identity(cert_info)
                .ok_or(HeaderApplicationError::Identity("identity-not-found"))?;
            if Self::is_invalid_header_value(identity) {
                return Err(HeaderApplicationError::Identity("invalid-identity"));
            }
            set_sensitive_request_header(session, &self.config.upstream_headers.consumer_header, identity)
                .map_err(|_| HeaderApplicationError::Mutation)?;
        }

        if !Self::is_invalid_header_value(&cert_info.fingerprint) {
            set_sensitive_request_header(
                session,
                &self.config.upstream_headers.fingerprint_header,
                &cert_info.fingerprint,
            )
            .map_err(|_| HeaderApplicationError::Mutation)?;
        }
        Ok(())
    }

    fn parse_single_cert_der(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
        // Anchor both delimiters. The PEM iterator skips unrelated blocks
        // and does not check that the end label matches the begin label.
        let body = bytes
            .trim_ascii()
            .strip_prefix(b"-----BEGIN CERTIFICATE-----")
            .and_then(|body| body.strip_suffix(b"-----END CERTIFICATE-----"))
            .filter(|body| (body.starts_with(b"\n") || body.starts_with(b"\r\n")) && body.ends_with(b"\n"))
            .ok_or("invalid-cert-pem")?;
        let encoded: Vec<_> = body
            .iter()
            .copied()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        STANDARD.decode(encoded).map_err(|_| "invalid-cert-pem")
    }

    fn verify_against_ca(&self, cert_pem: &[u8]) -> Result<Vec<u8>, &'static str> {
        if self.ca_pool.is_empty() {
            return Err("no-ca-configured");
        }
        let leaf_der = Self::parse_single_cert_der(cert_pem)?;
        self.verify_leaf_der(&leaf_der)?;
        Ok(leaf_der)
    }

    fn verify_leaf_der(&self, leaf_der: &[u8]) -> Result<(), &'static str> {
        if self.ca_pool.is_empty() {
            return Err("no-ca-configured");
        }
        if leaf_der.is_empty() {
            return Err("invalid-cert-pem");
        }
        if leaf_der.len() > MAX_LEAF_DER {
            return Err("oversized-client-cert");
        }

        let (remaining, leaf) = parse_x509_certificate(leaf_der).map_err(|_| "invalid-leaf-cert")?;
        if !remaining.is_empty() {
            return Err("invalid-leaf-cert");
        }
        if !leaf.validity().is_valid() {
            return Err("expired-leaf-cert");
        }

        let issuer_raw = leaf.issuer().as_raw();
        for ca in &self.ca_pool {
            if issuer_raw != ca.subject_der.as_slice() {
                continue;
            }
            // CA DER was successfully parsed at init; re-parse here only on issuer match
            // to obtain a borrowed SubjectPublicKeyInfo for signature verification.
            let Ok((_, ca_cert)) = parse_x509_certificate(&ca.cert_der) else {
                continue;
            };
            if leaf.verify_signature(Some(ca_cert.public_key())).is_ok() {
                return Ok(());
            }
        }

        Err("ca-verification-failed")
    }

    fn extract_from_header(
        &self,
        session: &dyn PluginSession,
    ) -> Result<(ClientCertInfo, Option<http::HeaderValue>), &'static str> {
        let fields = session
            .request_header_map()
            .get_all(&self.config.certificate_header_name);
        let mut values = fields.iter();
        let header = values.next().ok_or("missing-cert-header")?;
        if values.next().is_some() {
            return Err("duplicate-cert-header");
        }
        if header.as_bytes().len() > MAX_CERT_HEADER {
            return Err("oversized-client-cert");
        }
        let raw_value = header.to_str().map_err(|_| "invalid-cert-header")?.trim();
        let leaf_der = match self.config.certificate_header_format {
            CertHeaderFormat::Base64Encoded => {
                let body: Cow<'_, str> = if raw_value.bytes().any(|byte| byte.is_ascii_whitespace()) {
                    Cow::Owned(raw_value.chars().filter(|ch| !ch.is_ascii_whitespace()).collect())
                } else {
                    Cow::Borrowed(raw_value)
                };
                let leaf_der = STANDARD.decode(body.as_bytes()).map_err(|_| "invalid-base64-cert")?;
                self.verify_leaf_der(&leaf_der)?;
                leaf_der
            }
            CertHeaderFormat::UrlEncoded => {
                let cert_pem = percent_decode_str(raw_value)
                    .decode_utf8()
                    .map_err(|_| "invalid-url-encoded-cert")?;
                self.verify_against_ca(cert_pem.as_bytes())?
            }
        };
        let cert = X509::from_der(&leaf_der).map_err(|_| "invalid-cert-pem")?;
        let forward = (self.config.forward_policy == CertForwardPolicy::ForwardOnly).then(|| header.clone());
        Ok((extract_client_cert_info_from_cert(&cert), forward))
    }

    fn authenticate(
        &self,
        session: &mut dyn PluginSession,
    ) -> Result<(ClientCertInfo, Option<http::HeaderValue>), &'static str> {
        match self.config.mode {
            CertSourceMode::Header => {
                let trusted = self.trusted.as_ref().ok_or("untrusted-cert-source")?;
                let peer = session
                    .direct_peer_ip()
                    .parse::<std::net::IpAddr>()
                    .map_err(|_| "untrusted-cert-source")?;
                session.ensure_config_data_view();
                if !matches!(
                    trusted.evaluate(session, Some(peer.to_canonical()), false),
                    MatchState::True
                ) {
                    return Err("untrusted-cert-source");
                }
                self.extract_from_header(session)
            }
            CertSourceMode::Connection => {
                let info = session.client_cert_info().ok_or("no-client-cert")?;
                let forward = if self.config.forward_policy == CertForwardPolicy::SanitizeSet {
                    let der = session.verified_client_cert_der().ok_or("no-client-cert")?;
                    if der.is_empty() || der.len() > MAX_LEAF_DER {
                        return Err("invalid-client-cert");
                    }
                    let encoded = match self.config.certificate_header_format {
                        CertHeaderFormat::Base64Encoded => STANDARD.encode(der),
                        CertHeaderFormat::UrlEncoded => {
                            let pem = X509::from_der(&der)
                                .and_then(|cert| cert.to_pem())
                                .map_err(|_| "invalid-client-cert")?;
                            percent_encoding::percent_encode(&pem, percent_encoding::NON_ALPHANUMERIC).to_string()
                        }
                    };
                    if encoded.len() > MAX_CERT_HEADER {
                        return Err("oversized-client-cert");
                    }
                    Some(http::HeaderValue::try_from(encoded).map_err(|_| "invalid-client-cert")?)
                } else {
                    None
                };
                Ok((info.clone(), forward))
            }
        }
    }

    async fn reject(
        &self,
        session: &mut dyn PluginSession,
        plugin_log: &mut PluginLog,
        detail: &'static str,
    ) -> PluginRunningResult {
        plugin_log.push_err(detail);
        apply_auth_failure_delay(self.config.auth_failure_delay_ms).await;
        let _ = send_gateway_auth_error_response(
            session,
            self.config.error_status,
            &self.auth_challenge,
            None,
            &self.config.error_message,
        )
        .await;
        PluginRunningResult::ErrTerminateRequest
    }

    fn push_cert_deny(plugin_log: &mut PluginLog, detail: &'static str) {
        // Decode / load errors (push_err only); known deny labels get a push entry.
        let label = match detail {
            "expired-leaf-cert" => Some("Deny cert expired"),
            "ca-verification-failed" => Some("Deny cert untrusted"),
            "missing-cert-header" | "no-client-cert" => Some("Deny missing cert"),
            // Decode / load failures: push_err in reject() is sufficient.
            _ => None,
        };
        if let Some(l) = label {
            plugin_log.push(l);
        }
    }
}

#[async_trait]
impl RequestFilter for HeaderCertAuth {
    fn name(&self) -> &str {
        "HeaderCertAuth"
    }

    async fn run_request(&self, session: &mut dyn PluginSession, plugin_log: &mut PluginLog) -> PluginRunningResult {
        if self.config.require_backend_mtls && session.require_backend_mtls().is_err() {
            return self.header_failure(session, plugin_log).await;
        }
        let credential = self.authenticate(session);
        let name = &self.config.certificate_header_name;
        if self.clear_identity_headers(session).is_err() || session.remove_request_header(name).is_err() {
            return self.header_failure(session, plugin_log).await;
        }

        let result = credential
            .map_err(HeaderApplicationError::Identity)
            .and_then(|(info, forward)| {
                self.apply_headers(session, &info)?;
                if let Some(mut value) = forward {
                    value.set_sensitive(true);
                    session
                        .set_request_header_value(name, value)
                        .map_err(|_| HeaderApplicationError::Mutation)?;
                }
                Ok(())
            });
        let outcome = match result {
            Ok(()) => "cert verify:ok",
            Err(HeaderApplicationError::Mutation) => return self.header_failure(session, plugin_log).await,
            Err(HeaderApplicationError::Identity(_)) if self.config.allow_anonymous => {
                if self.set_anonymous_headers(session).is_err() {
                    return self.header_failure(session, plugin_log).await;
                }
                "Allow anonymous"
            }
            Err(HeaderApplicationError::Identity(detail)) => {
                Self::push_cert_deny(plugin_log, detail);
                return self.reject(session, plugin_log, detail).await;
            }
        };
        if session.seal_certificate_header(name).is_err() {
            return self.header_failure(session, plugin_log).await;
        }
        plugin_log.push(outcome);
        PluginRunningResult::GoodNext
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugins/http/header_cert_auth/plugin_test.rs"]
mod tests;
