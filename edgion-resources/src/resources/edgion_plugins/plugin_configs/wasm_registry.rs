//! Select Docker credentials identically for Controller binding and Gateway pulls.
use base64::Engine as _;
use serde::Deserialize;

/// Basic credentials selected from a dockerconfigjson for one registry host.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryAuth {
    pub username: String,
    pub password: String,
}

crate::redact::impl_redacted_debug!(RegistryAuth);

#[derive(Deserialize)]
struct DockerConfigJson {
    #[serde(default)]
    auths: std::collections::HashMap<String, DockerAuthEntry>,
}

#[derive(Deserialize)]
struct DockerAuthEntry {
    #[serde(default)]
    auth: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
}

/// Normalize a dockerconfigjson `auths` key to `host[:port]`: strip an
/// optional scheme, then anything from the first `/` on (covers the legacy
/// `https://index.docker.io/v1/` form).
fn normalize_auth_key(key: &str) -> &str {
    let key = key
        .strip_prefix("https://")
        .or_else(|| key.strip_prefix("http://"))
        .unwrap_or(key);
    key.split('/').next().unwrap_or("")
}

/// Return an explicit selection rank for a matching dockerconfigjson key.
/// The API host wins over Docker Hub aliases, and a literal `host[:port]`
/// key wins over URL-shaped variants for the same host. The final key tie
/// break makes selection independent of `HashMap` iteration order.
fn auth_key_rank<'a>(key: &'a str, registry: &str) -> Option<(usize, bool, &'a str)> {
    let normalized = normalize_auth_key(key);
    let candidate_rank = if normalized == registry {
        0
    } else if registry == "registry-1.docker.io" && normalized == "docker.io" {
        1
    } else if registry == "registry-1.docker.io" && normalized == "index.docker.io" {
        2
    } else {
        return None;
    };
    Some((candidate_rank, key != normalized, key))
}

impl super::OciImageRef {
    /// Missing, malformed or incomplete credentials cannot authorize this image.
    pub fn registry_auth(&self, json: &str) -> Option<RegistryAuth> {
        select_registry_auth(json, &self.api_host())
            .filter(|auth| !auth.username.trim().is_empty() && !auth.password.is_empty())
    }
}

fn select_registry_auth(json: &str, registry: &str) -> Option<RegistryAuth> {
    let parsed: DockerConfigJson = serde_json::from_str(json).ok()?;
    let (_, entry) = parsed
        .auths
        .into_iter()
        .filter(|(key, _)| auth_key_rank(key, registry).is_some())
        .min_by(|(a, _), (b, _)| auth_key_rank(a, registry).cmp(&auth_key_rank(b, registry)))?;
    if let Some(encoded) = entry.auth {
        let decoded = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
        let (username, password) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
        return Some(RegistryAuth {
            username: username.to_owned(),
            password: password.to_owned(),
        });
    }
    Some(RegistryAuth {
        username: entry.username?,
        password: entry.password?,
    })
}

#[cfg(test)]
#[path = "../../../../tests/unit/resources/edgion_plugins/plugin_configs/wasm_registry_test.rs"]
mod tests;
