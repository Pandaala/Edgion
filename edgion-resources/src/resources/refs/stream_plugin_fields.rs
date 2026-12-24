//! Actual Stream plugin fields; source checking does not redefine target grammar.
use super::link_sys_grants::LinkSysGrants;
use super::owned::OwnerSnapshot;
use super::ReferenceError;
use crate::resources::edgion_stream_plugins::{ConnectionRateLimitConfig, EdgionStreamPlugin};
use crate::EdgionStreamPlugins;

/// A cold loan of the actual connection limiter configuration and its owner.
/// No prepared catalogue or provider handle is retained.
///
/// ```compile_fail
/// use edgion_resources::EdgionStreamPlugins;
/// use edgion_resources::resources::refs::stream_plugin_fields::StreamConnectionRateLimitField;
/// fn cannot_drop_owner(owner: EdgionStreamPlugins) {
///     let field = StreamConnectionRateLimitField::from_plugins(&owner, 0).unwrap();
///     let config = field.configuration().unwrap();
///     drop(owner);
///     let _ = config.needs_redis();
/// }
/// ```
/// The actual owner cannot mutate while the field's configuration is borrowed.
///
/// ```compile_fail
/// use edgion_resources::EdgionStreamPlugins;
/// use edgion_resources::resources::refs::stream_plugin_fields::StreamConnectionRateLimitField;
/// fn cannot_change_owner(mut owner: EdgionStreamPlugins) {
///     let config = StreamConnectionRateLimitField::from_plugins(&owner, 0)
///         .unwrap().configuration().unwrap();
///     owner.metadata.name = None;
///     let _ = config.needs_redis();
/// }
/// ```
pub struct StreamConnectionRateLimitField<'a> {
    owner: &'a EdgionStreamPlugins,
    config: &'a ConnectionRateLimitConfig,
    enabled: bool,
}

impl<'a> StreamConnectionRateLimitField<'a> {
    pub fn from_plugins(owner: &'a EdgionStreamPlugins, index: usize) -> Option<Self> {
        let entry = owner.spec.plugins.as_ref()?.get(index)?;
        let EdgionStreamPlugin::ConnectionRateLimit(config) = &entry.plugin else {
            return None;
        };
        Some(Self {
            owner,
            config,
            enabled: entry.is_enabled(),
        })
    }

    pub(super) fn active_redis(&self) -> Option<&'a str> {
        self.config
            .redis_ref
            .as_deref()
            .filter(|_| self.enabled && self.config.needs_redis())
    }

    /// The schema still owns missing keys and inactive local-only dimensions.
    pub fn configuration(self) -> Result<&'a ConnectionRateLimitConfig, ReferenceError> {
        if self.enabled && self.config.needs_redis() {
            let owner = OwnerSnapshot::namespaced("edgion.io", "EdgionStreamPlugins", &self.owner.metadata);
            match self.config.redis_ref.as_deref() {
                Some(key) if super::link_sys_grants::valid_key(key) => {
                    LinkSysGrants::check(self.owner.spec.link_sys_grants.as_deref(), &owner, None, key)?;
                }
                // Missing and malformed keys still produce the schema's configuration error.
                _ => {
                    owner.source()?;
                }
            }
        }
        Ok(self.config)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/resources/refs/stream_plugin_fields_test.rs"]
mod tests;
