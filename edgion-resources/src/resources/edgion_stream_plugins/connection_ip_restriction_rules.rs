//! L4 ACL policy with reference-only IpList collections.
use crate::resources::edgion_plugins::ip_acl_refs::IpAclReferenceSet;
use crate::resources::edgion_plugins::{DefaultAction, IpSource, PluginValidation};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(super) fn default_stream_ip_source() -> IpSource {
    IpSource::DirectPeerIp
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionIpRestrictionRules {
    /// TCPRoute can select the trusted transport client after PROXY processing.
    #[serde(default = "default_stream_ip_source")]
    pub ip_source: IpSource,
    #[serde(flatten)]
    pub refs: IpAclReferenceSet,
    #[serde(default)]
    pub default_action: DefaultAction,
}
impl Default for ConnectionIpRestrictionRules {
    fn default() -> Self {
        Self {
            ip_source: default_stream_ip_source(),
            refs: Default::default(),
            default_action: Default::default(),
        }
    }
}
impl PluginValidation for ConnectionIpRestrictionRules {
    fn validation_error(&self) -> Option<String> {
        self.refs.validation_error()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/resources/edgion_stream_plugins/connection_ip_restriction_rules_test.rs"]
mod tests;
