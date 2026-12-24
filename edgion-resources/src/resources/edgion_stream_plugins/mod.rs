//! EdgionStreamPlugins custom resource definition
//!
//! EdgionStreamPlugins defines reusable plugin configurations for stream routes (TCP/UDP/TLS).
//!
//! Two-stage plugin model:
//! - `plugins` (Stage 1): ConnectionFilter — pre-TLS, IP-only
//! - `tls_route_plugins` (Stage 2): TlsRoute — post-handshake, post-route-match

use crate::resources::common::{ConditionsStatus, ControllerStatus};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// Submodules
pub mod connection_ip_restriction_rules;
pub mod connection_limit_config;
pub mod connection_rate_limit_config;
pub mod global_connection_ip_restriction;
pub mod stream_plugins;
pub mod tls_route_plugins;

pub use connection_ip_restriction_rules::ConnectionIpRestrictionRules;
pub use connection_limit_config::{ConnectionLimitConfig, PerSourceIpConnectionLimit, MAX_CONNECTION_LIMIT};
pub use connection_rate_limit_config::{
    ConnectionRateLimitConfig, PerListenerLimit, PerSourceIpLimit, PerSourceIpMode, MAX_REDIS_ACCEPT_TIMEOUT_MS,
};
pub use global_connection_ip_restriction::{GlobalConnectionIpRestrictionConfig, ProfileRules};
pub use stream_plugins::EdgionStreamPlugin;
pub use tls_route_plugins::TlsRouteStreamPlugin;

// Re-export plugin configs
pub use crate::resources::edgion_plugins::DefaultAction;

/// EdgionStreamPlugins defines reusable plugin configurations for stream protocols
#[derive(CustomResource, Serialize, Debug, Clone, JsonSchema)]
#[kube(
    group = "edgion.io",
    version = "v1",
    kind = "EdgionStreamPlugins",
    plural = "edgionstreamplugins",
    shortname = "esplugins",
    namespaced,
    status = "EdgionStreamPluginsStatus"
)]
#[serde(rename_all = "camelCase")]
pub struct EdgionStreamPluginsSpec {
    /// Controller decisions for cross-namespace LinkSys targets in this generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub link_sys_grants: Option<Box<crate::refs::link_sys_grants::LinkSysGrants>>,

    /// Controller-computed status for this deployment, transported to the Gateway.
    /// Never supplied by operators or used as the persisted status history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub current_status: Option<ConditionsStatus>,

    /// Stage 1 (ConnectionFilter) plugin configurations — pre-TLS, IP-only
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<StreamPluginEntry>>,

    /// Stage 2 (TlsRoute) plugin configurations — post-handshake, post-route-match
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_route_plugins: Option<Vec<TlsRoutePluginEntry>>,

    /// Unrecognized key paths found in the submitted document. Populated only on
    /// the Kubernetes watcher ingest path (see `schema_check::strict_ingest_enabled`);
    /// never serialized, never in the CRD schema.
    #[serde(skip)]
    #[schemars(skip)]
    pub unknown_fields: Vec<String>,
}

/// Deserialize-only mirror of [`EdgionStreamPluginsSpec`]; see
/// `EdgionPluginsSpecShadow` in `resources::edgion_plugins` for why this
/// exists.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EdgionStreamPluginsSpecShadow {
    link_sys_grants: Option<Box<crate::refs::link_sys_grants::LinkSysGrants>>,
    #[serde(default)]
    current_status: Option<ConditionsStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugins: Option<Vec<StreamPluginEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tls_route_plugins: Option<Vec<TlsRoutePluginEntry>>,
}

impl From<EdgionStreamPluginsSpecShadow> for EdgionStreamPluginsSpec {
    fn from(shadow: EdgionStreamPluginsSpecShadow) -> Self {
        EdgionStreamPluginsSpec {
            link_sys_grants: shadow.link_sys_grants,
            current_status: shadow.current_status,
            plugins: shadow.plugins,
            tls_route_plugins: shadow.tls_route_plugins,
            unknown_fields: Vec::new(),
        }
    }
}

/// Schema used by the unknown-key walk, built once.
///
/// `pub` for the same reason as `edgion_plugins_spec_schema`: the
/// FileSystem/etcd loader seam and Admin API write handlers need it outside
/// the Kubernetes-only `strict_ingest_enabled` gate.
pub fn edgion_stream_plugins_spec_schema() -> &'static schemars::Schema {
    static SCHEMA: std::sync::OnceLock<schemars::Schema> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| schemars::schema_for!(EdgionStreamPluginsSpec))
}

impl<'de> Deserialize<'de> for EdgionStreamPluginsSpec {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // See `EdgionPluginsSpec::deserialize` for the fast-path/gate rationale.
        if !crate::schema_check::strict_ingest_enabled() {
            return Ok(EdgionStreamPluginsSpecShadow::deserialize(d)?.into());
        }
        let value = serde_json::Value::deserialize(d)?;
        let unknown = crate::schema_check::unknown_key_paths(&value, edgion_stream_plugins_spec_schema());
        let mut spec: EdgionStreamPluginsSpec = EdgionStreamPluginsSpecShadow::deserialize(value)
            .map_err(serde::de::Error::custom)?
            .into();
        spec.unknown_fields = unknown;
        Ok(spec)
    }
}

/// Stream plugin entry with enable switch
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StreamPluginEntry {
    /// Whether this plugin is enabled (default: true)
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enable: bool,

    /// The actual plugin configuration
    #[serde(flatten)]
    pub plugin: EdgionStreamPlugin,
}

/// Helper functions for serde defaults
fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

impl StreamPluginEntry {
    /// Check if this plugin is enabled
    pub fn is_enabled(&self) -> bool {
        self.enable
    }

    /// Get the plugin type name
    pub fn type_name(&self) -> &'static str {
        self.plugin.type_name()
    }
}

/// TLS route stage plugin entry with enable switch
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TlsRoutePluginEntry {
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enable: bool,

    #[serde(flatten)]
    pub plugin: TlsRouteStreamPlugin,
}

impl TlsRoutePluginEntry {
    pub fn is_enabled(&self) -> bool {
        self.enable
    }

    pub fn type_name(&self) -> &'static str {
        self.plugin.type_name()
    }
}

/// Status of EdgionStreamPlugins.
pub type EdgionStreamPluginsStatus = ControllerStatus<ConditionsStatus>;

impl EdgionStreamPlugins {
    /// Get the namespace of this resource
    pub fn namespace(&self) -> Option<&str> {
        self.metadata.namespace.as_deref()
    }

    /// Get the name of this resource
    pub fn name(&self) -> &str {
        self.metadata.name.as_deref().unwrap_or("")
    }

    /// Check if this plugin has any plugins defined
    pub fn has_plugins(&self) -> bool {
        self.spec.plugins.as_ref().is_some_and(|p| !p.is_empty())
    }

    /// Get the total number of plugins
    pub fn plugin_count(&self) -> usize {
        self.spec.plugins.as_ref().map_or(0, |p| p.len())
    }
}

impl EdgionStreamPlugins {
    /// Unsupported types invalidate the source before enable or policy filtering.
    pub fn unsupported_plugin_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for (index, entry) in self.spec.plugins.iter().flatten().enumerate() {
            if matches!(entry.plugin, EdgionStreamPlugin::Unsupported) {
                errors.push(format!("plugins[{index}]: unsupported plugin type"));
            }
        }
        for (index, entry) in self.spec.tls_route_plugins.iter().flatten().enumerate() {
            if matches!(entry.plugin, TlsRouteStreamPlugin::Unsupported) {
                errors.push(format!("tlsRoutePlugins[{index}]: unsupported plugin type"));
            }
        }
        errors
    }
}
