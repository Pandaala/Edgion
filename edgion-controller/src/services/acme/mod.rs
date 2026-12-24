//! ACME Controller-side modules
//!
//! - `acme_client` - ACME protocol client wrapping instant-acme
//! - `service` - Background orchestrator for certificate issuance/renewal

use std::time::Duration;

use edgion_resources::duration::parse_duration;
use edgion_resources::resources::edgion_acme::{AcmeChallenge, EdgionAcme};

pub mod acme_client;
mod readiness;
mod secret_io;
pub mod service;

pub use service::{notify_resource_changed, start_acme_service, stop_acme_service, trigger_resource};

const CHALLENGE_TTL: Duration = Duration::from_secs(600);

/// Admission and execution must agree on the difference between omission and zero.
pub(crate) fn http01_wait(challenge: &AcmeChallenge) -> Result<Option<Duration>, &'static str> {
    let AcmeChallenge::Http01 {
        wait_instead_of_self_check,
        ..
    } = challenge;
    let Some(value) = wait_instead_of_self_check else {
        return Ok(None);
    };
    let delay = parse_duration(value)
        .map_err(|_| "EdgionAcme: challenge.waitInsteadOfSelfCheck requires a GEP-2257 duration such as 10s")?;
    if delay >= CHALLENGE_TTL {
        return Err("EdgionAcme: challenge.waitInsteadOfSelfCheck must be shorter than the 10m challenge lifetime");
    }
    Ok(Some(delay))
}

/// ACME supports only core Secret targets, with Gateway API reference defaults.
/// Keep admission and every credential consumer on the same target contract.
pub(crate) fn validate_secret_references(acme: &EdgionAcme) -> Result<(), &'static str> {
    use edgion_resources::resources::refs::acme_fields::AcmeRefs;
    let refs = AcmeRefs::from_acme(acme);
    refs.account().token().validated().map_err(|_| {
        "privateKeySecretRef must reference a core Secret (group='', kind='Secret') with valid source/name/namespace"
    })?;
    if let Some(field) = refs.eab() {
        field.token().validated().map_err(|_| "externalAccountBinding.keySecretRef must reference a core Secret (group='', kind='Secret') with valid source/name/namespace")?;
    }
    Ok(())
}
