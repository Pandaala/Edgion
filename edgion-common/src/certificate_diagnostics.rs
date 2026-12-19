//! Read-only certificate summaries. Never serialize a Secret, key, DER or parser error.
use crate::cert_util::LeafValidity;
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use x509_parser::prelude::*;

/// Bound the filtered inventory so every row has a valid offset.
pub const MAX_CERTIFICATE_ROWS: usize = 10_001;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CertificateQuery {
    pub namespace: Option<String>,
    pub name: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

impl CertificateQuery {
    pub fn limit(&self) -> usize {
        self.limit.unwrap_or(20)
    }
    pub fn offset(&self) -> usize {
        self.offset.unwrap_or(0)
    }

    pub fn validate(&self) -> bool {
        fn segment(value: &str, max: usize) -> bool {
            !value.is_empty()
                && value.len() <= max
                && !value.contains("..")
                && value != "."
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        }
        (1..=50).contains(&self.limit())
            && self.offset() < MAX_CERTIFICATE_ROWS
            && self.namespace.as_deref().is_none_or(|ns| segment(ns, 63))
            && self
                .name
                .as_deref()
                .is_none_or(|name| self.namespace.is_some() && segment(name, 253))
    }

    /// The named route and the collection have distinct RBAC verbs.
    pub fn for_path(mut self, path: Option<(String, String)>) -> Option<Self> {
        if self.name.is_some() {
            return None;
        }
        if let Some((namespace, name)) = path {
            if self.namespace.is_some() {
                return None;
            }
            self.namespace = Some(namespace);
            self.name = Some(name);
        }
        self.validate().then_some(self)
    }

    pub fn matches(&self, namespace: &str, name: &str) -> bool {
        self.namespace.as_deref().is_none_or(|ns| ns == namespace) && self.name.as_deref().is_none_or(|n| n == name)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum CertificateRole {
    Controller,
    Gateway,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificatePage {
    pub role: CertificateRole,
    pub items: Vec<CertificateRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificateRow {
    pub namespace: String,
    pub name: String,
    pub uid: Option<String>,
    pub resource_version: Option<String>,
    pub source: String,
    pub owner: Option<String>,
    pub listener: Option<String>,
    pub reference_index: Option<usize>,
    pub state: String,
    pub last_update_rejected: bool,
    pub certificate: Option<CertificateInfo>,
    pub key_matches_certificate: Option<bool>,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificateInfo {
    pub serial_number: String,
    pub subject: String,
    pub issuer: String,
    pub dns_names: Vec<String>,
    pub dns_names_truncated: bool,
    pub key_algorithm: String,
    pub not_before: String,
    pub not_after: String,
    pub remaining_seconds: i64,
    pub time_status: String,
    pub chain_length: usize,
}

/// Derive the current leaf state at observation time, independently of admission.
pub fn certificate_info(leaf_der: &[u8], chain_length: usize, now: i64) -> Option<CertificateInfo> {
    if leaf_der.len() > crate::tls_validation::MAX_CA_BUNDLE_BYTES_PER_REF || chain_length == 0 {
        return None;
    }
    let (rest, cert) = X509Certificate::from_der(leaf_der).ok()?;
    if !rest.is_empty() || cert.raw_serial().len() > 64 {
        return None;
    }
    let validity = LeafValidity::from_certificate(&cert);
    let timestamp = |t| DateTime::from_timestamp(t, 0).map(|v| v.to_rfc3339_opts(SecondsFormat::Secs, true));
    let mut dns_names = Vec::new();
    let mut dns_names_truncated = false;
    if let Some(san) = cert.subject_alternative_name().ok()? {
        for name in &san.value.general_names {
            if let GeneralName::DNSName(dns) = name {
                if dns_names.len() == 32 {
                    dns_names_truncated = true;
                    break;
                }
                if dns.len() > 253 || !dns.bytes().all(|b| b.is_ascii_graphic()) {
                    dns_names_truncated = true;
                    continue;
                }
                dns_names.push((*dns).to_owned());
            }
        }
    }
    let algorithm = match cert.public_key().algorithm.algorithm.to_id_string().as_str() {
        "1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.10" => "RSA",
        "1.2.840.10045.2.1" => "ECDSA",
        "1.3.101.112" => "Ed25519",
        _ => "Other",
    };
    let display_name = |name: &X509Name<'_>| {
        if name.as_raw().len() > 1024 {
            return "[too long]".to_owned();
        }
        name.to_string().chars().filter(|c| !c.is_control()).take(512).collect()
    };
    Some(CertificateInfo {
        serial_number: cert.raw_serial_as_string(),
        subject: display_name(cert.subject()),
        issuer: display_name(cert.issuer()),
        dns_names,
        dns_names_truncated,
        key_algorithm: algorithm.into(),
        not_before: timestamp(validity.not_before)?,
        not_after: timestamp(validity.not_after)?,
        remaining_seconds: validity.remaining_seconds(now),
        time_status: match validity.validity_error(now) {
            None => "Valid",
            Some(_) if now < validity.not_before => "NotYetValid",
            Some(_) => "Expired",
        }
        .into(),
        chain_length,
    })
}
