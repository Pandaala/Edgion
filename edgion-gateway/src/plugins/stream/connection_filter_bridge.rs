//! Bridge between Edgion's StreamPlugin system and Pingora listener admission.
//!
//! This module provides `StreamPluginConnectionFilter`, which runs the
//! listener's `StreamPluginRuntime`. The listener's `ListenerAdmissionFilter`
//! (Pingora's `ConnectionFilter`) calls it after counting the connection.
//!
//! This allows reusing `EdgionStreamPlugins` resources (e.g., IP restriction) as
//! early TCP-level connection filters after accept, but before inbound PROXY
//! parsing, TLS handshake, or HTTP parsing. The listener's fatal PROXY-policy
//! guard runs before this bridge and remains authoritative.
//!
//! ## Usage
//!
//! Configured via Gateway annotation:
//! ```yaml
//! metadata:
//!   annotations:
//!     edgion.io/edgion-stream-plugins: "policy-name"
//! ```
//! The bare resource name is resolved in the Gateway's own namespace; cross-
//! namespace attachment is not supported.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};

use super::source_connections::{SourceConnectionSlot, SourceConnections};
use super::stream_plugin_trait::{StreamContext, StreamLayer, StreamPluginResult};
use crate::observe::metrics::{global_metrics, DownstreamConnectionRejectReason};
use crate::plugins::publication::{global_publisher, ConnectionView, PluginPublication, PluginScope};
use crate::runtime::matching::route::{check_gateway_listener_match, ResolvedParentRef};
use edgion_resources::ListenerKey;

/// Resolve the logical route owner and policy from one immutable publication.
/// The index is used only for ownership; business Gateway metadata stays with
/// its existing protocol context.
pub(crate) fn resolve_route_owner_scope(
    publication: &PluginPublication,
    listener: &ListenerKey,
    parents: &[ResolvedParentRef],
    hostname: &str,
    namespace: &str,
    kind: &str,
) -> Option<(Arc<crate::runtime::gateway_info::GatewayInfo>, Arc<PluginScope>)> {
    let index = publication.listener_index(listener)?;
    let owner = check_gateway_listener_match(parents, index, hostname, namespace, kind)?;
    let gateway = publication.gateway(owner.gateway_key())?;
    gateway
        .scope
        .available
        .then(|| (Arc::clone(owner), Arc::clone(&gateway.scope)))
}

/// Dynamic listener admission. Every call pins the latest common connection
/// view for all serving Gateways on this physical listener. Invoked by the
/// listener's `ListenerAdmissionFilter` after the connection is counted.
pub struct StreamPluginConnectionFilter {
    listener_key: ListenerKey,
    listener_port: u16,
    // Owned by the physical listener, independent of policy publications.
    sources: OnceLock<Arc<SourceConnections>>,
}

impl std::fmt::Debug for StreamPluginConnectionFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamPluginConnectionFilter")
            .field("listener_key", &self.listener_key)
            .field("listener_port", &self.listener_port)
            .finish_non_exhaustive()
    }
}

/// Admission state moved into the accepted stream's permit on success.
#[derive(Default)]
#[must_use]
pub struct StreamAdmission {
    _source: Option<SourceConnectionSlot>,
}

impl StreamPluginConnectionFilter {
    pub(crate) fn listener_key(&self) -> &ListenerKey {
        &self.listener_key
    }

    pub fn new(listener_key: ListenerKey, listener_port: u16) -> Self {
        Self {
            listener_key,
            listener_port,
            sources: OnceLock::new(),
        }
    }

    /// Run the listener's effective Stage-1 chain. `ordinal` is this socket's
    /// position in the listener's live-connection count (including itself).
    pub async fn accept(&self, addr: Option<&SocketAddr>, ordinal: u64) -> Option<StreamAdmission> {
        let publication = global_publisher().snapshot();
        let view = publication.connection(&self.listener_key);
        drop(publication);
        self.accept_view(view, addr, ordinal).await
    }

    async fn accept_view(
        &self,
        view: ConnectionView,
        addr: Option<&SocketAddr>,
        ordinal: u64,
    ) -> Option<StreamAdmission> {
        let resource = match view {
            ConnectionView::Empty => return Some(StreamAdmission::default()),
            ConnectionView::Unavailable => return None,
            ConnectionView::Ready(resource) => resource,
        };
        let runtime = &resource.stream_plugin_runtime;
        if runtime.is_empty() {
            return Some(StreamAdmission::default());
        }
        let Some(addr) = addr else {
            // A source cap cannot admit an unidentified peer. Preserve the
            // existing non-inet behavior for chains without a source cap.
            return (!runtime.requires_source_slot).then(StreamAdmission::default);
        };
        let peer = canonical_peer_ip(addr);
        let mut ctx = StreamContext::new(peer, self.listener_port, StreamLayer::Stage1, ordinal);
        let mut admission = StreamAdmission::default();
        if runtime.requires_source_slot {
            let sources = self.sources.get_or_init(Arc::default);
            let Some((slot, count)) = sources.acquire(peer) else {
                global_metrics().downstream_connection_rejected(DownstreamConnectionRejectReason::Listener);
                return None;
            };
            ctx.source_active_connections = Some(count);
            admission._source = Some(slot);
        }
        matches!(runtime.run(&ctx).await, StreamPluginResult::Allow).then_some(admission)
    }
}

fn canonical_peer_ip(addr: &SocketAddr) -> IpAddr {
    addr.ip().to_canonical()
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/stream/connection_filter_bridge_test.rs"]
mod tests;
