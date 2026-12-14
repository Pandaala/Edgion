//! Connection ACL over referenced central IpLists.
use crate::plugins::common::ip_acl::CompiledIpAcl;
use crate::plugins::runtime::edgion_config_data::capture_global_edgion_config_data_snapshot;
use crate::plugins::stream::stream_plugin_trait::{
    access_decision_to_stream_result, StreamContext, StreamPlugin, StreamPluginResult,
};
use async_trait::async_trait;
use edgion_resources::refs::ip_list_fields::ConnectionIpListEntry;
use edgion_resources::refs::ReferenceError;
use edgion_resources::resources::edgion_plugins::{IpSource, PluginValidation};
use std::sync::Arc;
const PLUGIN_NAME: &str = "StreamIpRestriction";
pub struct StreamIpRestriction {
    ip_source: IpSource,
    acl: Arc<CompiledIpAcl>,
}
impl StreamIpRestriction {
    pub(crate) fn from_bound(entry: ConnectionIpListEntry<'_>) -> Result<Self, ReferenceError> {
        if entry.config().validation_error().is_some() {
            return Err(ReferenceError::UnsupportedTarget);
        }
        Ok(Self {
            ip_source: entry.config().ip_source.clone(),
            acl: CompiledIpAcl::from_bound(entry.references(), &entry.config().default_action)?,
        })
    }
}
#[async_trait]
impl StreamPlugin for StreamIpRestriction {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }
    fn requires_remote_ip(&self) -> bool {
        self.ip_source == IpSource::RemoteIp
    }
    async fn on_connection(&self, ctx: &StreamContext) -> StreamPluginResult {
        let Some(ip) = ctx.select_ip(&self.ip_source) else {
            return StreamPluginResult::Deny("stream:remote_ip_unavailable".into());
        };
        let view = capture_global_edgion_config_data_snapshot();
        access_decision_to_stream_result(self.acl.evaluate_in(Some(&view), Some(ip)), || {})
    }
}
#[cfg(test)]
#[path = "../../../../tests/unit/plugins/stream/ip_restriction/stream_ip_restriction_test.rs"]
mod tests;
