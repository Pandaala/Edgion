//! Bound work and copy only the selected TLS fields while the store is locked.
//! All parsing and key validation happens after releasing the read lock.
use super::SecretStore;
use crate::certificate_diagnostics::{
    certificate_info, CertificatePage, CertificateQuery, CertificateRole, CertificateRow, MAX_CERTIFICATE_ROWS,
};
use crate::tls_validation::{
    check_parsed_pair, parse_strict_certificate_chain, parse_strict_private_key_pem, KeyCertMatchError,
    MAX_CA_BUNDLE_BYTES_PER_REF, MAX_PRIVATE_KEY_BYTES,
};
use edgion_resources::constants::secret_keys::tls::{CERT, KEY};
use k8s_openapi::api::core::v1::Secret;

const MAX_PAGE_MATERIAL: usize = 8 * 1024 * 1024;

struct Material {
    row: CertificateRow,
    cert: Option<Vec<u8>>,
    key: Option<Vec<u8>>,
}

fn candidate(secret: &Secret) -> bool {
    secret.type_.as_deref() == Some("kubernetes.io/tls")
        || secret.data.as_ref().is_some_and(|data| data.contains_key(CERT))
}

impl Material {
    fn copy(secret: &Secret, budget: &mut usize) -> Option<Self> {
        let metadata = &secret.metadata;
        if [
            metadata.name.as_ref(),
            metadata.namespace.as_ref(),
            metadata.uid.as_ref(),
            metadata.resource_version.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|s| s.len() > 512)
        {
            return None;
        }
        let mut row = CertificateRow {
            namespace: metadata.namespace.as_deref().unwrap_or("default").to_owned(),
            name: metadata.name.clone()?,
            uid: metadata.uid.clone(),
            resource_version: metadata.resource_version.clone(),
            source: "Secret".into(),
            state: "Observed".into(),
            ..Default::default()
        };
        let mut field = |name: &str, cap: usize, missing: &str, large: &str| match secret
            .data
            .as_ref()
            .and_then(|data| data.get(name))
        {
            None => {
                row.reasons.push(missing.into());
                Some(None)
            }
            Some(v) if v.0.len() > cap => {
                row.reasons.push(large.into());
                Some(None)
            }
            Some(v) => {
                *budget = budget.checked_sub(v.0.len())?;
                Some(Some(v.0.clone()))
            }
        };
        let cert = field(
            CERT,
            MAX_CA_BUNDLE_BYTES_PER_REF,
            "MissingCertificate",
            "CertificateTooLarge",
        )?;
        let key = field(KEY, MAX_PRIVATE_KEY_BYTES, "MissingPrivateKey", "PrivateKeyTooLarge")?;
        Some(Self { row, cert, key })
    }

    fn summarize(self, now: i64) -> CertificateRow {
        let Self { mut row, cert, key } = self;
        let Some(cert) = cert else { return row };
        let Ok(chain) = parse_strict_certificate_chain(&cert) else {
            row.reasons.push("InvalidCertificate".into());
            return row;
        };
        let leaf = &chain.certificates_der[0];
        row.certificate = certificate_info(leaf, chain.certificates_der.len(), now);
        if row.certificate.is_none() {
            row.reasons.push("InvalidCertificate".into());
        }
        if let Some(key) = key {
            match parse_strict_private_key_pem(&key).and_then(|parsed| check_parsed_pair(leaf, &parsed)) {
                Ok(()) => row.key_matches_certificate = Some(true),
                Err(KeyCertMatchError::Mismatch(_)) => {
                    row.key_matches_certificate = Some(false);
                    row.reasons.push("KeyMismatch".into());
                }
                Err(KeyCertMatchError::KeyParse(_)) => row.reasons.push("InvalidPrivateKey".into()),
                Err(KeyCertMatchError::CertParse(_)) => row.reasons.push("InvalidCertificate".into()),
            }
        }
        row
    }
}

impl SecretStore {
    /// One ordered runtime observation. None indicates an invalid or over-budget page.
    /// Call on a blocking worker. No credential material escapes this function.
    pub fn certificate_page(&self, query: &CertificateQuery, now: i64) -> Option<CertificatePage> {
        if !query.validate() {
            return None;
        }
        let (materials, next_offset) = {
            let map = self.secrets.read();
            let end = query.offset() + query.limit();
            let mut keys = Vec::new();
            if let (Some(ns), Some(name)) = (&query.namespace, &query.name) {
                let key = Self::make_key(Some(ns), name);
                for lookup in std::iter::once(key.as_str()).chain((ns == "default").then_some(name.as_str())) {
                    if let Some((k, s)) = map.get_key_value(lookup) {
                        if candidate(s) {
                            keys.push(k);
                        }
                    }
                }
            } else {
                for (k, s) in map.iter() {
                    let Some(name) = s.metadata.name.as_deref() else {
                        continue;
                    };
                    if !query.matches(s.metadata.namespace.as_deref().unwrap_or("default"), name) || !candidate(s) {
                        continue;
                    }
                    if keys.len() >= MAX_CERTIFICATE_ROWS {
                        return None;
                    }
                    keys.push(k);
                }
            }
            keys.sort_unstable();
            let next = (keys.len() > end).then_some(end);
            let mut budget = MAX_PAGE_MATERIAL;
            let selected = keys
                .into_iter()
                .skip(query.offset())
                .take(query.limit())
                .map(|key| {
                    let mut material = Material::copy(map.get(key)?, &mut budget)?;
                    // Gateway resolution rejects coexisting bare and explicit default identities.
                    let row = &mut material.row;
                    if row.namespace == "default"
                        && map.contains_key(&row.name)
                        && map.contains_key(&Self::make_key(Some("default"), &row.name))
                    {
                        row.reasons.push("AmbiguousSecretIdentity".into());
                    }
                    Some(material)
                })
                .collect::<Option<Vec<_>>>()?;
            (selected, next)
        };
        Some(CertificatePage {
            role: CertificateRole::Controller,
            items: materials.into_iter().map(|m| m.summarize(now)).collect(),
            next_offset,
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/secret/certificate_page_test.rs"]
mod tests;
