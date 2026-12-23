//! Stream plugin runtime for executing stream plugins

use super::stream_plugin_trait::{StreamContext, StreamPlugin, StreamPluginResult};
use crate::plugins::stream::{
    ConnectionLimitPlugin, ConnectionRateLimitPlugin, GeoIpLocationStreamPlugin, GlobalConnectionIpRestrictionPlugin,
    StreamIpRestriction,
};
use edgion_resources::refs::ip_list_fields::{IpListSide, StreamIpListBindings};
use edgion_resources::refs::stream_plugin_fields::StreamConnectionRateLimitField;
use edgion_resources::resources::edgion_plugins::PluginValidation;
use edgion_resources::resources::edgion_stream_plugins::{
    ConnectionRateLimitConfig, EdgionStreamPlugin, StreamPluginEntry,
};
use edgion_resources::resources::plugin_policy::{CompiledPluginPolicy, PluginFamily};
use std::borrow::Cow;
use std::sync::Arc;

pub(super) type StreamEntryOutcome = Result<Arc<dyn StreamPlugin>, &'static str>;

/// Runtime for executing stream plugins
#[derive(Clone)]
pub struct StreamPluginRuntime {
    /// Ordered list of plugins to execute
    plugins: Vec<Arc<dyn StreamPlugin>>,
    requires_remote_ip: bool,
    pub(super) requires_source_slot: bool,
}

impl std::fmt::Debug for StreamPluginRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamPluginRuntime")
            .field("plugin_count", &self.plugins.len())
            .finish()
    }
}

impl Default for StreamPluginRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamPluginRuntime {
    /// Create an empty runtime
    pub fn new() -> Self {
        Self {
            plugins: Vec::new(),
            requires_remote_ip: false,
            requires_source_slot: false,
        }
    }

    /// Reject every attachment of a source containing an unsupported type.
    pub(crate) fn unsupported_source() -> Self {
        Self {
            requires_remote_ip: false,
            requires_source_slot: false,
            plugins: vec![Arc::new(FailClosedStreamPlugin {
                reason: "unsupported stream plugin type".into(),
            })],
        }
    }

    /// The caller binds these slots to one immutable source generation. Only
    /// allowed entries acquire executable references in the resulting view.
    pub(super) fn from_owner_cached(
        binding: &StreamIpListBindings<'_>,
        resource_key: &str,
        policy: Option<&CompiledPluginPolicy>,
        cache: &mut [Option<StreamEntryOutcome>],
    ) -> Self {
        let entries = binding.owner().spec.plugins.as_deref().unwrap_or_default();
        let mut plugins: Vec<Arc<dyn StreamPlugin>> = Vec::new();
        let mut requires_source_slot = false;
        // First policy Block reason encountered, if any. Inserted at the
        // front of `plugins` after the loop so it dominates the chain
        // regardless of the restricted entry's original position (mirrors the
        // HTTP "gate first" semantics).
        let mut policy_block_reason: Option<Cow<'static, str>> = None;
        let mut invalid_config_reason: Option<Cow<'static, str>> = None;

        for (index, entry) in entries.iter().enumerate() {
            if matches!(entry.plugin, EdgionStreamPlugin::Unsupported) {
                invalid_config_reason.get_or_insert_with(|| "unsupported stream plugin type".into());
                continue;
            }
            if !entry.is_enabled() {
                continue;
            }

            // Policy is selected by the admitted Gateway scope before entry
            // construction. Stream admission has no HTTP response status.
            let action = policy.and_then(|policy| policy.action_for(PluginFamily::Stream, entry.type_name()));
            match action {
                Some(edgion_resources::resources::plugin_policy::PluginPolicyAction::Block { .. }) => {
                    if policy_block_reason.is_none() {
                        policy_block_reason =
                            Some(format!("plugin disabled by policy: stream/{}", entry.type_name()).into());
                    }
                    continue;
                }
                Some(edgion_resources::resources::plugin_policy::PluginPolicyAction::Bypass) => {
                    continue;
                }
                None => {}
            }

            let Ok(rate_limit_config) = StreamConnectionRateLimitField::from_plugins(binding.owner(), index)
                .map(|field| field.configuration())
                .transpose()
            else {
                invalid_config_reason.get_or_insert_with(|| "invalid owning LinkSys reference".into());
                continue;
            };

            if let Some(field) = binding.global_entry(index).and_then(|entry| entry.selector()) {
                if field.validate_owner().is_err() {
                    invalid_config_reason.get_or_insert_with(|| "invalid owning ConfigData reference".into());
                    continue;
                }
                if !matches!(field.runtime_key(), Ok(Some(_))) {
                    // Rebuild the base-only outcome; never carry an old Selector key.
                    cache[index] = None;
                }
            }
            let acl_valid = match &entry.plugin {
                EdgionStreamPlugin::IpRestriction(config) => {
                    config.validation_error().is_none()
                        && binding.connection_entry(index).is_some_and(|entry| {
                            let refs = entry.references();
                            refs.validate_owner().is_ok()
                                && refs.read_scopes(IpListSide::Allow).is_ok()
                                && refs.read_scopes(IpListSide::Deny).is_ok()
                        })
                }
                EdgionStreamPlugin::GlobalConnectionIpRestriction(config) => {
                    config.validation_error().is_none()
                        && binding.global_entry(index).is_some_and(|entry| {
                            !config.enable
                                || entry.profiles().all(|(_, refs)| {
                                    refs.validate_owner().is_ok()
                                        && refs.read_scopes(IpListSide::Allow).is_ok()
                                        && refs.read_scopes(IpListSide::Deny).is_ok()
                                })
                        })
                }
                _ => true,
            };
            if !acl_valid {
                cache[index] = None;
                let reason = match &entry.plugin {
                    EdgionStreamPlugin::IpRestriction(config) if config.validation_error().is_some() => {
                        "invalid stream/IpRestriction configuration"
                    }
                    EdgionStreamPlugin::GlobalConnectionIpRestriction(_) => {
                        "invalid stream/GlobalConnectionIpRestriction configuration"
                    }
                    _ => "invalid owning IP reference",
                };
                invalid_config_reason.get_or_insert_with(|| reason.into());
                continue;
            }
            // Cold construction validates the rule copy and all original proofs.
            // A reused entry must still validate this owner's proofs before execution.
            if let Some(geo) = cache[index].as_ref().and_then(|_| binding.geo_entry(index)) {
                let valid = geo.config().check_fields(true).is_none()
                    && geo
                        .leaves()
                        .all(|leaf| leaf.validate_owner().is_ok() && leaf.read_scopes().is_ok());
                if !valid {
                    cache[index] = None;
                    invalid_config_reason.get_or_insert_with(|| "invalid stream/GeoIpLocation configuration".into());
                    continue;
                }
            }
            let outcome = match &mut cache[index] {
                Some(outcome) => outcome,
                slot @ None => {
                    let outcome = Self::build_entry(entry, binding, resource_key, index, rate_limit_config);
                    if let Err(reason) = outcome {
                        if matches!(entry.plugin, EdgionStreamPlugin::GeoIpLocation(_)) {
                            // Static-invalid Geo rules and proofs never occupy a cache slot.
                            invalid_config_reason.get_or_insert_with(|| reason.into());
                            continue;
                        }
                        tracing::error!(
                            component = "stream_plugin_runtime",
                            plugin = entry.type_name(),
                            resource_key,
                            error_class = "invalid configuration",
                            "Invalid stream plugin configuration; all connections will be denied",
                        );
                    }
                    slot.insert(outcome)
                }
            };
            match outcome {
                Ok(plugin) => {
                    requires_source_slot |= matches!(&entry.plugin,
                        EdgionStreamPlugin::ConnectionLimit(config) if config.per_source_ip.is_some());
                    plugins.push(Arc::clone(plugin));
                }
                Err(reason) => {
                    invalid_config_reason.get_or_insert_with(|| (*reason).into());
                }
            }
        }

        let gate = policy_block_reason.or(invalid_config_reason);
        let requires_remote_ip = gate.is_none() && plugins.iter().any(|plugin| plugin.requires_remote_ip());
        if let Some(reason) = gate {
            requires_source_slot = false;
            plugins.insert(0, Arc::new(FailClosedStreamPlugin { reason }));
        }

        Self {
            plugins,
            requires_remote_ip,
            requires_source_slot,
        }
    }

    pub(crate) fn requires_remote_ip(&self) -> bool {
        self.requires_remote_ip
    }

    fn build_entry(
        entry: &StreamPluginEntry,
        binding: &StreamIpListBindings<'_>,
        resource_key: &str,
        index: usize,
        rate_limit_config: Option<&ConnectionRateLimitConfig>,
    ) -> StreamEntryOutcome {
        match &entry.plugin {
            EdgionStreamPlugin::Unsupported => Err("unsupported stream plugin type"),
            EdgionStreamPlugin::IpRestriction(config) => {
                if config.validation_error().is_some() {
                    return Err("invalid stream/IpRestriction configuration");
                }
                StreamIpRestriction::from_bound(binding.connection_entry(index).ok_or("invalid owning IP reference")?)
                    .map(|plugin| Arc::new(plugin) as Arc<dyn StreamPlugin>)
                    .map_err(|_| "invalid owning IP reference")
            }
            EdgionStreamPlugin::GlobalConnectionIpRestriction(_) => GlobalConnectionIpRestrictionPlugin::from_bound(
                binding.global_entry(index).ok_or("invalid owning IP reference")?,
            )
            .map(|plugin| Arc::new(plugin) as Arc<dyn StreamPlugin>)
            .map_err(|_| "invalid stream/GlobalConnectionIpRestriction configuration"),
            EdgionStreamPlugin::ConnectionRateLimit(_) => {
                let config = rate_limit_config.ok_or("invalid owning LinkSys reference")?;
                if config.validation_error().is_some() {
                    return Err("invalid stream/ConnectionRateLimit configuration");
                }
                Ok(Arc::new(ConnectionRateLimitPlugin::new(
                    config,
                    &crate::plugins::common::entry_scope(resource_key, None, index),
                )))
            }
            EdgionStreamPlugin::ConnectionLimit(config) => {
                ConnectionLimitPlugin::new(config).map(|plugin| Arc::new(plugin) as Arc<dyn StreamPlugin>)
            }
            EdgionStreamPlugin::GeoIpLocation(_) => GeoIpLocationStreamPlugin::from_bound(
                binding.geo_entry(index).ok_or("invalid owning Geo IP reference")?,
            )
            .map(|plugin| Arc::new(plugin) as Arc<dyn StreamPlugin>)
            .map_err(|_| "invalid stream/GeoIpLocation configuration"),
        }
    }

    /// Execute all plugins in order
    /// Returns Deny on first plugin that denies, otherwise Allow
    pub async fn run(&self, ctx: &StreamContext) -> StreamPluginResult {
        // Route sessions cannot supply a listener slot. Reject the entire
        // attachment before an earlier rate limiter can consume quota.
        if self.requires_source_slot
            && (ctx.layer != super::StreamLayer::Stage1 || ctx.source_active_connections.is_none())
        {
            return StreamPluginResult::Deny("stream:listener_source_slot_unavailable".into());
        }
        if self.requires_remote_ip && ctx.remote_ip.is_none() {
            return StreamPluginResult::Deny("stream:remote_ip_unavailable".into());
        }
        for plugin in &self.plugins {
            match plugin.on_connection(ctx).await {
                StreamPluginResult::Allow | StreamPluginResult::AllowWithIpListWarning(_) => continue,
                denied => return denied,
            }
        }

        StreamPluginResult::Allow
    }

    /// Check if runtime has any plugins
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }
}

/// Always-deny gate for policy blocks and invalid published configurations.
struct FailClosedStreamPlugin {
    reason: Cow<'static, str>,
}

#[async_trait::async_trait]
impl StreamPlugin for FailClosedStreamPlugin {
    fn name(&self) -> &str {
        "FailClosed"
    }

    async fn on_connection(&self, _ctx: &StreamContext) -> StreamPluginResult {
        StreamPluginResult::Deny(self.reason.clone())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/stream/stream_plugin_runtime_test.rs"]
mod tests;
