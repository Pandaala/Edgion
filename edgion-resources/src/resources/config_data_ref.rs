//! Leaf reference type for `EdgionConfigData`.
//!
//! Lives outside `edgion_config_data/mod.rs` so `Condition` can name
//! `EdgionConfigDataRef` without compiling `request_access_url_allow_list`
//! (that module imports `plugin_configs`, which imports `conditions`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Reference to an EdgionConfigData resource by name (and optional namespace).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EdgionConfigDataRef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Controller denial marker for ConfigData consumers such as selectors.
    /// IpList consumers clear this imported metadata during binding and use
    /// their ordered read scopes plus current list visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub ref_denied: Option<crate::resources::common::RefDenied>,
}
