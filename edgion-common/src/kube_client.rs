//! Shared Kubernetes client construction for Controller and CLI entry points.

use kube::{Client, Config};
use std::time::Duration;

/// Infer authentication and cluster settings using the standard Kube loaders.
pub async fn default_client() -> anyhow::Result<Client> {
    let config = client_config(Config::infer().await.map_err(inference_error)?);
    Ok(Client::try_from(config)?)
}

// Kube wraps parse errors with the original source excerpt, potentially
// including tokens. Drop the complete chain for that case, including Debug.
fn inference_error(error: impl Into<anyhow::Error>) -> anyhow::Error {
    let error = error.into();
    for cause in error.chain() {
        if let Some(kube::config::KubeconfigError::Parse(_)) = cause.downcast_ref() {
            return anyhow::anyhow!("Invalid kubeconfig YAML. Check KUBECONFIG or the default kubeconfig file.");
        }
    }
    error
}

/// Keep Edgion's request policy explicit across Kube major upgrades.
fn client_config(mut config: Config) -> Config {
    config.default_retry = false;
    config.read_timeout = Some(Duration::from_secs(295));
    // In-cluster inference has already loaded root_cert. Retain the static
    // snapshot used by Edgion rather than introducing periodic CA-file reloads.
    // With no explicit CA, Kube uses the platform certificate verifier.
    config.root_cert_file = None;
    config
}

#[cfg(test)]
#[path = "../tests/unit/kube_client_test.rs"]
mod tests;
