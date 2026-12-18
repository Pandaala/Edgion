//! EdgionConfigData resource definition
//!
//! EdgionConfigData is a general-purpose, hot-swappable metadata/overlay primitive.
//! Each EdgionConfigData contains exactly one `ConfigEntry` variant:
//!
//! | Group | Variant | Notes |
//! |-------|---------|-------|
//! | Standard primitive | `KeyList` | Unified string+regex list |
//! | Standard primitive | `IpList` | CIDR range list |
//! | Policy data | `RequestAccessUrlAllowList` | URL allow candidates bound by RequestAccessPolicy |
//! | Security policy | `ProxyProtocolTrust` | Strict inbound PROXY sender trust policy |
//! | Selector | `Selector` | Active-profile selector via `activeProfileRef` (GlobalConnectionIpRestriction) |
//! | Regional settings | `ClusterRegionSetting` | Required local identity and destination table via `clusterRegionRef` |
//! | Executable policy data | `WafRuleBundle` | Strict WAF inputs with optional content pins |
//! | WAF policy | `WafPolicy` | Named bundle combinations selected by a consuming plugin |
//! | Wasm module | `WasmArtifact` | Source, optional byte digest and download credentials |
//! | Escape hatch | `Misc` | Third-party / unknown payloads |
//!
//! The envelope controls enablement and visibility. Only Selector names an active profile.

pub use crate::plugin_configs::wasm::WasmArtifact;
pub mod ip_group;
pub mod ip_list;
pub mod key_list;
pub mod region_route;
pub mod request_access_url_allow_list;
pub mod selector;
pub(crate) mod waf_crs_selection;
pub use waf_crs_selection::MissingCrsInfrastructure;
pub mod waf_policy;
pub mod waf_rule_bundle;
pub mod waf_tags;
pub use waf_tags::{inspect_local_waf_tags, WafTagQuery, WafTagReport, MAX_WAF_TAG_REPORT_BYTES};

pub use ip_group::IpGroup;
pub use ip_list::IpListData;
pub use key_list::{KeyGroup, KeyListData, KeyMatchMode, MetaDataItem};
pub use region_route::{validate_regions, ClusterRegionSetting, RegionTableValidation};
pub use request_access_url_allow_list::RequestAccessUrlAllowListData;
pub use selector::Selector;
pub use waf_policy::{
    PreparedWafPolicySelections, WafBundleRef, WafPolicyData, WafProfile, WafRuleIdRange, WafRuleSelection,
    WafRuleSelectionExpr, WafSelectionSummary,
};
pub use waf_rule_bundle::{WafBundleMember, WafRuleBundleData};

use crate::resources::common::Condition;
use crate::resources::proxy_protocol::{
    CanonicalProxyProtocolTrustPolicy, ProxyProtocolConfigErrorCode, ProxyProtocolTrustPolicy,
};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Controls which namespaces may reference this EdgionConfigData cross-namespace.
/// `Namespace` (default): cross-ns refs require a matching `ReferenceGrant`.
/// `Cluster`: any namespace may reference it (no grant needed).
/// Only consulted when `is_reference_grant_validation_enabled()` is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "PascalCase")]
pub enum ConfigDataVisibility {
    #[default]
    Namespace,
    Cluster,
}

fn default_enable() -> bool {
    true
}

pub use crate::resources::config_data_ref::EdgionConfigDataRef;

/// EdgionConfigData is a general-purpose, hot-swappable metadata/overlay primitive
/// referenced by EdgionPlugins and EdgionStreamPlugins.
#[derive(CustomResource, Serialize, Clone, Debug, JsonSchema)]
#[kube(
    group = "edgion.io",
    version = "v1",
    kind = "EdgionConfigData",
    plural = "edgionconfigdata",
    namespaced,
    status = "EdgionConfigDataStatus"
)]
#[serde(rename_all = "camelCase")]
pub struct EdgionConfigDataSpec {
    /// Controller-computed status for this deployment, transported to the Gateway.
    /// Never supplied by operators or used as the persisted status history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub current_status: Option<EdgionConfigDataStatus>,

    /// Defaults to true. A disabled resource is unavailable to consumers.
    /// Canary uses its base profile, RequestAccessPolicy denies requests for a
    /// disabled Selector, and RegionRoute follows its configured failure policy.
    #[serde(default = "default_enable")]
    pub enable: bool,

    /// Cross-namespace reference visibility. See `ConfigDataVisibility`.
    #[serde(default)]
    pub visibility: ConfigDataVisibility,

    /// The data entry. Each EdgionConfigData contains exactly one entry,
    /// discriminated by the `type` tag.
    pub data: ConfigEntry,

    /// Unrecognized key paths found in the submitted document. Populated only on
    /// operator-authored ingest paths; never serialized and never exposed in the
    /// CRD schema.
    #[serde(skip)]
    #[schemars(skip)]
    pub unknown_fields: Vec<String>,
}

/// Deserialize-only mirror of [`EdgionConfigDataSpec`]. `unknown_fields` is
/// derived from the submitted document and therefore is intentionally absent.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EdgionConfigDataSpecShadow {
    #[serde(default)]
    current_status: Option<EdgionConfigDataStatus>,
    #[serde(default = "default_enable")]
    enable: bool,
    #[serde(default)]
    visibility: ConfigDataVisibility,
    data: ConfigEntry,
}

impl From<EdgionConfigDataSpecShadow> for EdgionConfigDataSpec {
    fn from(shadow: EdgionConfigDataSpecShadow) -> Self {
        Self {
            current_status: shadow.current_status,
            enable: shadow.enable,
            visibility: shadow.visibility,
            data: shadow.data,
            unknown_fields: Vec::new(),
        }
    }
}

impl EdgionConfigDataSpec {
    fn rejects_envelope_active(&self) -> bool {
        matches!(
            self.data,
            ConfigEntry::WafPolicy(_)
                | ConfigEntry::WafRuleBundle(_)
                | ConfigEntry::ProxyProtocolTrust(_)
                | ConfigEntry::WasmArtifact(_)
        )
    }

    /// Report the submitted key before the transport-safe disabled state obscures its cause.
    pub fn unsupported_active_error(&self) -> Option<&'static str> {
        (self.rejects_envelope_active() && self.unknown_fields.iter().any(|path| path == "active"))
            .then_some("Remove the unsupported field spec.active")
    }

    /// Merge sorted schema findings with the strict key detected before normalization.
    /// A wide document can exhaust the walk budget before it reaches that key.
    pub fn set_ingest_unknown_fields(&mut self, mut paths: Vec<String>) {
        if self.unsupported_active_error().is_some() {
            if let Err(index) = paths.binary_search_by(|path| path.as_str().cmp("active")) {
                // The walker charges one node for the root, leaving room for this key.
                paths.insert(index, "active".into());
            }
        }
        self.unknown_fields = paths;
    }

    /// Validate a ProxyProtocolTrust entry without losing ingest-time unknown
    /// field findings. Consumers must use this instead of canonicalizing the
    /// policy directly so a typo can never be accepted after lenient capture.
    pub fn canonical_proxy_protocol_trust_policy(
        &self,
    ) -> Option<Result<CanonicalProxyProtocolTrustPolicy, ProxyProtocolConfigErrorCode>> {
        let ConfigEntry::ProxyProtocolTrust(policy) = &self.data else {
            return None;
        };
        if self
            .unknown_fields
            .iter()
            .any(|path| path == "data.config" || path.starts_with("data.config."))
        {
            return Some(Err(ProxyProtocolConfigErrorCode::InvalidPolicy));
        }
        Some(policy.canonicalize())
    }
}

/// Cached production schema used by all EdgionConfigData unknown-key checks.
pub fn edgion_config_data_spec_schema() -> &'static schemars::Schema {
    static SCHEMA: std::sync::OnceLock<schemars::Schema> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| schemars::schema_for!(EdgionConfigDataSpec))
}

impl<'de> Deserialize<'de> for EdgionConfigDataSpec {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let artifact = value.pointer("/data/type").and_then(|v| v.as_str()) == Some("WasmArtifact");
        let unknown = crate::schema_check::strict_ingest_enabled()
            .then(|| crate::schema_check::unknown_key_paths(&value, edgion_config_data_spec_schema()));
        let valid_artifact_envelope = artifact && WasmArtifact::valid_envelope(&value);
        let has_active = value.get("active").is_some();
        let parsed = EdgionConfigDataSpecShadow::deserialize(value);
        let mut spec: Self = match parsed {
            // Serde can also decode a tagged enum from [tag, payload]. Require
            // the named envelope for every decoded artifact, regardless of tag syntax.
            Ok(v) if valid_artifact_envelope || !matches!(v.data, ConfigEntry::WasmArtifact(_)) => v.into(),
            Err(e) if !artifact => return Err(serde::de::Error::custom(e)),
            _ => Self {
                current_status: None,
                enable: false,
                visibility: Default::default(),
                // Keep the known type and discard every untrusted value. Empty
                // required fields remain invalid across a conf-sync round trip.
                data: ConfigEntry::WasmArtifact(Box::new(WasmArtifact {
                    source: Default::default(),
                    sha256: None,
                })),
                unknown_fields: Vec::new(),
            },
        };
        // The removed key must not disappear into a valid strict policy on reserialization.
        // WasmArtifact already rejects it in valid_envelope. Preserve no submitted value.
        if has_active && spec.rejects_envelope_active() {
            spec.enable = false;
            spec.unknown_fields.push("active".into());
        }
        if let Some(paths) = unknown {
            spec.set_ingest_unknown_fields(paths);
        }
        Ok(spec)
    }
}

/// Status of EdgionConfigData.
///
/// Conditions follow Gateway API conventions:
/// - `Accepted`: spec is syntactically and semantically valid (per-variant validation passed).
/// - `ResolvedRefs`: required references resolve with the current grants and material.
#[derive(Default, Serialize, Deserialize, Debug, PartialEq, Clone, JsonSchema)]
pub struct EdgionConfigDataStatus {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}

/// A single data entry — the core payload of an EdgionConfigData resource.
///
/// Discriminated by `type` tag in serialized form:
/// ```yaml
/// data:
///   type: KeyList
///   config:
///     matchMode: exact
///     items: [...]
/// ```
///
/// The `Misc` variant is an escape hatch for third-party, experimental, or
/// unknown payloads whose schema is not defined here.  Its `config` is open
/// (`x-kubernetes-preserve-unknown-fields` at the CRD level).
/// **Use `Misc` only when no typed first-party variant fits the use-case.**
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "config")]
pub enum ConfigEntry {
    /// Key-value list with configurable match mode (exact string or regex).
    /// Merges the legacy StringList and RegexList into a single type.
    KeyList(KeyListData),

    /// IP address / CIDR range list for IP-based filtering.
    IpList(IpListData),

    /// Named URL allow candidates imported by RequestAccessPolicy. The
    /// Controller binds nested IP/Secret references into the referring plugin.
    RequestAccessUrlAllowList(RequestAccessUrlAllowListData),

    /// Strict, non-overlay inbound PROXY protocol sender trust policy. This
    /// variant is all-or-nothing and never participates in fail-to-base.
    ProxyProtocolTrust(ProxyProtocolTrustPolicy),

    /// Generic active-profile selector. Carries only `active` (the profile name to
    /// activate) + an optional `description`. Referenced via `activeProfileRef` from a
    /// `GlobalConnectionIpRestriction` stream plugin (and reusable by other
    /// profile-based consumers later). Switches among the consumer's git-owned
    /// profiles; fail-to-base on absent/unknown/type-mismatch.
    Selector(Selector),

    /// Local cluster/region identity and the complete RegionRoute destination table.
    /// Referenced via required `clusterRegionRef` in RegionRouteConfig.
    /// Unavailable settings follow the consumer's failOpen/statusOnError policy.
    ClusterRegionSetting(ClusterRegionSetting),

    /// Strict, non-overlay WAF rule and phrase-asset bundle. Standalone
    /// validation checks structure and integrity; the consumer compiles it.
    WafRuleBundle(WafRuleBundleData),

    /// Named bundle combinations with one default, selected by a consuming plugin.
    WafPolicy(WafPolicyData),

    /// Shared Wasm bytecode source. Consumers reference this resource using artifactRefs.
    WasmArtifact(Box<WasmArtifact>),

    /// Escape hatch for third-party, experimental, or unknown payloads.
    /// The `config` content is not validated — use sparingly and only when no
    /// typed first-party variant fits.  `x-kubernetes-preserve-unknown-fields`
    /// applies at the CRD level (no schema validation by the API server).
    Misc(serde_json::Value),
    /// Unknown extensions are invalid and retain no opaque payload.
    #[serde(other, deserialize_with = "crate::resources::common::discard_unsupported_config")]
    #[schemars(skip)]
    Unsupported,
}

impl Serialize for ConfigEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use crate::resources::common::{EmptyExtensionConfig, ExtensionEnvelope};
        match self {
            Self::KeyList(config) => ExtensionEnvelope {
                kind: "KeyList",
                config,
            }
            .serialize(serializer),
            Self::IpList(config) => ExtensionEnvelope { kind: "IpList", config }.serialize(serializer),
            Self::RequestAccessUrlAllowList(config) => ExtensionEnvelope {
                kind: "RequestAccessUrlAllowList",
                config,
            }
            .serialize(serializer),
            Self::ProxyProtocolTrust(config) => ExtensionEnvelope {
                kind: "ProxyProtocolTrust",
                config,
            }
            .serialize(serializer),
            Self::Selector(config) => ExtensionEnvelope {
                kind: "Selector",
                config,
            }
            .serialize(serializer),
            Self::ClusterRegionSetting(config) => ExtensionEnvelope {
                kind: "ClusterRegionSetting",
                config,
            }
            .serialize(serializer),
            Self::WafRuleBundle(config) => ExtensionEnvelope {
                kind: "WafRuleBundle",
                config,
            }
            .serialize(serializer),
            Self::WafPolicy(config) => ExtensionEnvelope {
                kind: "WafPolicy",
                config,
            }
            .serialize(serializer),
            Self::WasmArtifact(config) => ExtensionEnvelope {
                kind: "WasmArtifact",
                config,
            }
            .serialize(serializer),
            Self::Misc(config) => ExtensionEnvelope { kind: "Misc", config }.serialize(serializer),
            Self::Unsupported => ExtensionEnvelope {
                kind: "Unsupported",
                config: &EmptyExtensionConfig {},
            }
            .serialize(serializer),
        }
    }
}

impl EdgionConfigData {
    /// Get the data type name of this data entry.
    pub fn data_type(&self) -> &str {
        match &self.spec.data {
            ConfigEntry::KeyList(_) => "KeyList",
            ConfigEntry::IpList(_) => "IpList",
            ConfigEntry::RequestAccessUrlAllowList(_) => "RequestAccessUrlAllowList",
            ConfigEntry::ProxyProtocolTrust(_) => "ProxyProtocolTrust",
            ConfigEntry::Selector(_) => "Selector",
            ConfigEntry::ClusterRegionSetting(_) => "ClusterRegionSetting",
            ConfigEntry::WafRuleBundle(_) => "WafRuleBundle",
            ConfigEntry::WafPolicy(_) => "WafPolicy",
            ConfigEntry::WasmArtifact(_) => "WasmArtifact",
            ConfigEntry::Misc(_) => "Misc",
            ConfigEntry::Unsupported => "Unsupported",
        }
    }

    /// Validate the data payload and return a list of human-readable error messages.
    ///
    /// An empty result means "no problems found". Errors are suitable for inclusion in an
    /// `Accepted=False/reason=Invalid` status condition by the Controller, and are also
    /// emitted as warnings by the data-plane `pre_parse` hook (see `impl_resource_meta!`).
    pub fn validate_pre_parse(&self) -> Vec<String> {
        if let Some(error) = self.spec.unsupported_active_error() {
            return vec![error.into()];
        }
        let mut errors = Vec::new();
        match &self.spec.data {
            // IpList compilation is partial-good (see the partial-good spec): bad entries are
            // skipped at index-build time and surfaced via the PartiallyInvalid status condition,
            // NOT rejected here. KeyList/ClusterRegionSetting remain all-or-nothing.
            ConfigEntry::WasmArtifact(a) => {
                if let Err(e) = a.validate_descriptor() {
                    errors.push(e)
                }
                if let Some(fields) = crate::refs::artifact::ArtifactFields::new(self) {
                    if fields.tokens().any(|t| t.validated().is_err()) {
                        errors.push("invalid artifact fetch reference".into())
                    }
                }
            }
            ConfigEntry::IpList(_) => {}
            ConfigEntry::RequestAccessUrlAllowList(data) => {
                if let Err(error) = data.validate() {
                    errors.push(error);
                }
            }
            ConfigEntry::ProxyProtocolTrust(_) => {
                if self
                    .spec
                    .canonical_proxy_protocol_trust_policy()
                    .is_some_and(|result| result.is_err())
                {
                    errors.push("ProxyProtocolTrust invalid: policy validation failed".to_string());
                }
            }
            ConfigEntry::KeyList(key_list) => {
                if let Err(e) = crate::matcher::key_group_helpers::validate_key_groups_structure(
                    &key_list.items,
                    &key_list.match_mode,
                ) {
                    errors.push(format!("KeyList invalid: {}", e));
                }
            }
            // Selector is always structurally valid; the active-name ↔ profile check is a
            // consumer-side concern (done at connection time against the plugin's profiles).
            ConfigEntry::Selector(_) => {}
            ConfigEntry::ClusterRegionSetting(ov) => {
                // Validate identity, local membership and the complete destination table.
                if let Err(e) = ov.validate_and_init() {
                    errors.push(format!("ClusterRegionSetting invalid: {}", e));
                }
            }
            ConfigEntry::WafPolicy(policy) => {
                if !self.spec.enable {
                    errors.push("WafPolicy requires enable=true".to_string());
                }
                if self
                    .spec
                    .unknown_fields
                    .iter()
                    .any(|path| path == "data.config" || path.starts_with("data.config."))
                {
                    errors.push("WafPolicy contains unknown config fields".to_string());
                }
                if let Err(error) = policy.validate_shape() {
                    errors.push(error);
                }
            }
            ConfigEntry::WafRuleBundle(bundle) => {
                if !self.spec.enable {
                    errors.push("WafRuleBundle requires enable=true".to_string());
                }
                if self
                    .spec
                    .unknown_fields
                    .iter()
                    .any(|path| path == "data.config" || path.starts_with("data.config."))
                {
                    errors.push("WafRuleBundle contains unknown config fields".to_string());
                }
                if let Err(error) = bundle.validate() {
                    errors.push(error);
                }
            }
            // Misc: the payload is opaque; no schema validation is performed here.
            ConfigEntry::Misc(_) => {}
            ConfigEntry::Unsupported => {
                errors.push("Unsupported spec.data.type; use a supported type or upgrade Edgion".to_string())
            }
        }
        errors
    }

    /// Return the namespace/name key string for this resource ("name" if cluster-scoped).
    pub fn key_name_str(&self) -> String {
        if let Some(namespace) = &self.metadata.namespace {
            format!("{}/{}", namespace, self.metadata.name.as_deref().unwrap_or(""))
        } else {
            self.metadata.name.as_deref().unwrap_or("").to_string()
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/resources/edgion_config_data/mod_test/ref_denied_tests.rs"]
mod ref_denied_tests;

#[cfg(test)]
#[path = "../../../tests/unit/resources/edgion_config_data/mod_test/visibility_tests.rs"]
mod visibility_tests;

#[cfg(test)]
#[path = "../../../tests/unit/resources/edgion_config_data/mod_test.rs"]
mod tests;
