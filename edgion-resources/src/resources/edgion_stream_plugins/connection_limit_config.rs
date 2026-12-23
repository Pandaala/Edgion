//! Concurrent-connection cap config for `EdgionStreamPlugin::ConnectionLimit`.
//!
//! The aggregate cap applies to the attachment scope that runs the plugin: a Gateway
//! annotation caps live sockets per physical listener at accept (before PROXY
//! parsing and the TLS handshake); a TCPRoute annotation caps connections in
//! that TCP listener's route stage; a UDPRoute annotation caps that UDP
//! listener's sessions. Only Gateway listeners can also cap the number of
//! concurrent connections per direct peer. The listener owns both counts.

use crate::resources::edgion_plugins::PluginValidation;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Largest accepted `maxConnections`.
pub const MAX_CONNECTION_LIMIT: u64 = 10_000_000;

/// Concurrent-connection caps. At least one dimension must be configured.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionLimitConfig {
    /// Maximum concurrent connections (UDP: sessions) across all sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 10000000))]
    pub max_connections: Option<u64>,
    /// Gateway listener only. Uses the physical peer before PROXY parsing.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "decode_source_limit"
    )]
    pub per_source_ip: Option<PerSourceIpConnectionLimit>,
}

/// Local cap per canonical direct peer IP on one physical listener.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PerSourceIpConnectionLimit {
    /// Maximum concurrent connections from this peer.
    #[schemars(range(min = 1, max = 10000000))]
    pub max_connections: u64,
}

// The CRD preserves plugin config. Keep a malformed source block readable in
// typed lists without dropping the cap or retaining the submitted payload.
// Zero is outside the accepted range and stays invalid across conf_sync.
fn decode_source_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PerSourceIpConnectionLimit>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields, rename_all_fields = "camelCase")]
    enum Source {
        Valid { max_connections: u64 },
        Invalid(serde::de::IgnoredAny),
    }
    let max_connections = match Source::deserialize(deserializer)? {
        Source::Valid { max_connections } => max_connections,
        Source::Invalid(_) => 0,
    };
    Ok(Some(PerSourceIpConnectionLimit { max_connections }))
}

impl PluginValidation for ConnectionLimitConfig {
    fn validation_error(&self) -> Option<String> {
        if self.max_connections.is_none() && self.per_source_ip.is_none() {
            return Some("At least one of 'maxConnections' or 'perSourceIp' must be set".to_string());
        }
        if let Some(value) = self.max_connections.filter(|n| !(1..=MAX_CONNECTION_LIMIT).contains(n)) {
            return Some(format!(
                "'maxConnections' must be between 1 and {MAX_CONNECTION_LIMIT}, got {value}"
            ));
        }
        if self
            .per_source_ip
            .as_ref()
            .is_some_and(|s| !(1..=MAX_CONNECTION_LIMIT).contains(&s.max_connections))
        {
            return Some(format!(
                "'perSourceIp.maxConnections' must be between 1 and {MAX_CONNECTION_LIMIT} and is the only supported perSourceIp field"
            ));
        }
        None
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/resources/edgion_stream_plugins/connection_limit_config_test.rs"]
mod tests;
