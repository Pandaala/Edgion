pub(crate) mod curve_policy;
pub(crate) mod downstream_policy;
pub mod fips_host;
pub mod fips_profile;
pub mod runtime;
pub mod store;
pub mod validation;

#[cfg(feature = "boringssl")]
pub mod boringssl;

pub use store::{create_tls_handler, get_global_tls_store};
pub use validation::{validate_cert, CertValidationError, CertValidationResult};
// Re-export gateway listener TLS matcher helpers from the runtime matching layer.
pub use crate::runtime::matching::{
    get_gateway_tls_matcher, match_gateway_tls, rebuild_gateway_tls_matcher, GatewayTlsEntry, GatewayTlsMatcher,
};

/// Stable identity of ordered Secret data, independent of Kubernetes metadata.
pub(crate) fn secret_data_fingerprint(secret: &k8s_openapi::api::core::v1::Secret) -> [u8; 32] {
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    if let Some(data) = secret.data.as_ref() {
        digest.update((data.len() as u64).to_be_bytes());
        for (key, value) in data {
            digest.update((key.len() as u64).to_be_bytes());
            digest.update(key.as_bytes());
            let value = &value.0;
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
        }
    } else {
        digest.update(0u64.to_be_bytes());
    }
    digest.finalize().into()
}
