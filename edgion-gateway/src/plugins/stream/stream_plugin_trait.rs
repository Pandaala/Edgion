//! Stream plugin trait definition

use async_trait::async_trait;
use std::borrow::Cow;
use std::net::IpAddr;

use edgion_resources::diagnostic::IpListUnavailable;
use edgion_resources::resources::edgion_plugins::{AccessDecision, DefaultAction, IpSource};

/// Result of stream plugin execution
#[derive(Debug, Clone)]
pub enum StreamPluginResult {
    /// Allow the connection to proceed
    Allow,
    /// Allowed after skipping a deny list. A later denial supersedes this warning.
    AllowWithIpListWarning(IpListUnavailable),
    /// Deny with a borrowed fixed reason or an owned dynamic reason.
    Deny(Cow<'static, str>),
    /// Deny because a live IP list could not be read. Safe for connection logs.
    DenyIpList(IpListUnavailable),
}

/// Execution layer for a stream plugin chain.
///
/// This is intentionally closed because it is emitted as the bounded `layer`
/// label on `edgion_geoip_denied_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamLayer {
    /// Listener-level connection filter, before route matching.
    Stage1,
    /// TCPRoute-level plugin execution.
    Tcp,
}

impl StreamLayer {
    /// Return the bounded metric-label representation.
    pub(crate) const fn as_metric_label(self) -> &'static str {
        match self {
            Self::Stage1 => "stage1",
            Self::Tcp => "tcp",
        }
    }
}

/// Translate an [`AccessDecision`] into a [`StreamPluginResult`], invoking
/// `on_deny` once on each deny outcome (used by the connection-IP-restriction
/// plugins that also need to record a deny metric).
///
/// Centralised here so the deny-reason string literals (`ip:deny:group=...`,
/// `ip:deny:not-in-allow`, `ip:deny:default`) cannot drift between the three
/// stream IP-restriction call sites — any future format change applies in one
/// place and downstream consumers parsing deny reasons (metrics labels, audit
/// logs) stay in sync.
pub(crate) fn access_decision_to_stream_result(
    outcome: crate::plugins::common::ip_acl::IpAclDecision,
    on_deny: impl FnOnce(),
) -> StreamPluginResult {
    match outcome.decision {
        AccessDecision::AllowByGroup(_) | AccessDecision::Default(DefaultAction::Allow) => outcome
            .unavailable
            .map_or(StreamPluginResult::Allow, StreamPluginResult::AllowWithIpListWarning),
        AccessDecision::DenyByGroup(g) => {
            on_deny();
            StreamPluginResult::Deny(format!("ip:deny:group={}", g).into())
        }
        AccessDecision::DenyByWhitelistMiss => {
            on_deny();
            match outcome.unavailable {
                Some(reason) => StreamPluginResult::DenyIpList(reason),
                None => StreamPluginResult::Deny("ip:deny:not-in-allow".into()),
            }
        }
        AccessDecision::Default(DefaultAction::Deny) => {
            on_deny();
            StreamPluginResult::Deny("ip:deny:default".into())
        }
    }
}

/// Context for stream plugin execution
#[derive(Debug, Clone)]
pub struct StreamContext {
    /// Physical downstream transport peer IP.
    pub direct_peer_ip: IpAddr,
    /// Effective transport identity after TCP handshake trust processing.
    /// Unavailable at listener admission and on UDP.
    pub remote_ip: Option<IpAddr>,
    /// Listener port that received the connection
    pub listener_port: u16,
    /// Explicit execution layer used by bounded per-layer metrics.
    pub layer: StreamLayer,
    /// Admission ordinal in the current attachment scope: live connections
    /// (UDP: sessions) counted by the scope owner, including this one.
    pub active_connections: u64,
    /// Live tracked sockets for this physical listener and canonical direct
    /// peer, including this admission. Only present with a held source slot.
    pub source_active_connections: Option<u64>,
}

impl StreamContext {
    /// Create a new stream context for an explicit execution layer.
    pub fn new(direct_peer_ip: IpAddr, listener_port: u16, layer: StreamLayer, active_connections: u64) -> Self {
        Self {
            direct_peer_ip,
            remote_ip: None,
            listener_port,
            layer,
            active_connections,
            source_active_connections: None,
        }
    }

    pub(crate) fn select_ip(&self, source: &IpSource) -> Option<IpAddr> {
        match source {
            IpSource::DirectPeerIp => Some(self.direct_peer_ip),
            IpSource::RemoteIp => self.remote_ip,
        }
    }
}

/// Connection-context plugin contract used at listener admission, during
/// TCP/UDP route-owned lifecycles. TLSRoute configurations use the separate
/// [`crate::plugins::stream::TlsRoutePlugin`] contract.
#[async_trait]
pub trait StreamPlugin: Send + Sync {
    /// Get the plugin name
    fn name(&self) -> &str;

    /// Evaluated when compiling a view, before any admission can consume quota.
    fn requires_remote_ip(&self) -> bool {
        false
    }

    /// Evaluate the supplied [`StreamContext`] for this lifecycle invocation.
    async fn on_connection(&self, ctx: &StreamContext) -> StreamPluginResult;
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/stream/stream_plugin_trait_test.rs"]
mod tests;
