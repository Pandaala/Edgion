use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::common::KeyGet;
use crate::resources::edgion_plugins::PluginValidation;

use super::upstream_fallback::{default_upstream_fallback, default_upstream_reject, UpstreamFallback};

/// DynamicInternalUpstream plugin configuration
///
/// Routes the request to a specific BackendRef selected by request metadata,
/// bypassing weighted round-robin backend selection. The target BackendRef
/// must exist in the route's backend_refs list.
///
/// Unlike DirectEndpoint which targets a specific endpoint IP, DynamicInternalUpstream
/// targets a specific BackendRef (Service), and normal load balancing still
/// applies within that service's endpoints.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DynamicInternalUpstreamConfig {
    /// A strictly higher priority can replace an earlier upstream selection.
    #[serde(default)]
    pub upstream_priority: u16,

    /// Source to extract the routing key from.
    ///
    /// Typical sources:
    /// - Header: `{ type: header, name: "X-Backend-Target" }`
    /// - Query:  `{ type: query, name: "backend" }`
    /// - Ctx:    `{ type: ctx, name: "target_backend" }`
    /// - Cookie: `{ type: cookie, name: "backend_group" }`
    pub from: KeyGet,

    /// Optional regex to extract the routing key from the raw value.
    ///
    /// Example: if `from` yields "group=premium;region=us",
    /// use regex `group=(\w+)` with group 1 to extract "premium".
    ///
    /// If not set, the raw value is used directly as the routing key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<DynUpstreamExtract>,

    /// Explicit mapping rules from routing key values to backend_ref targets.
    ///
    /// - If provided: the routing key is matched against rules (first match wins)
    /// - If omitted/empty: "direct mode" — the routing key is used directly as
    ///   the backend_ref name to look up in the route's backend_refs
    ///
    /// Direct mode is useful when combined with CtxSet plugin for pre-computation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<DynUpstreamRule>>,

    /// Behavior when the routing key is missing from the request.
    ///
    /// - `fallback` (default): keep any earlier upstream selection
    /// - `reject`: return 400 Bad Request
    #[serde(default = "default_upstream_fallback")]
    pub on_missing: UpstreamFallback,

    /// Behavior when no rule matches the routing key (rules mode only).
    /// In direct mode, this is not applicable (see on_invalid instead).
    ///
    /// - `fallback` (default): keep any earlier upstream selection
    /// - `reject`: return 400 Bad Request
    #[serde(default = "default_upstream_fallback")]
    pub on_no_match: UpstreamFallback,

    /// Behavior when the resolved backend_ref is not usable: not found in the
    /// route's backend_refs list, or present but denied by ReferenceGrant.
    ///
    /// - `reject` (default): return 403 Forbidden (potential misconfiguration)
    /// - `fallback`: keep any earlier upstream selection
    #[serde(default = "default_upstream_reject")]
    pub on_invalid: UpstreamFallback,

    // === Compiled regex cache ===
    #[serde(skip)]
    #[schemars(skip)]
    pub compiled_regex: Option<regex::Regex>,
}

/// Rule mapping a routing key value to a target backend_ref
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DynUpstreamRule {
    /// Value to match against the routing key (exact match)
    pub value: String,

    /// Target backend_ref identification
    pub backend_ref: DynUpstreamTarget,
}

/// Target backend_ref identification
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DynUpstreamTarget {
    /// Name of the target backend_ref (must match a backend_ref in the route)
    pub name: String,

    /// Optional namespace of the target backend_ref.
    /// If not specified, matches by name only.
    /// If specified, both name and namespace must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Regex extraction configuration for routing key
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DynUpstreamExtract {
    /// Regex pattern to apply to the raw value
    pub regex: String,

    /// Capture group index (0 = full match, 1 = first group, etc.)
    /// Default: 1
    #[serde(default = "default_group")]
    pub group: usize,
}

fn default_group() -> usize {
    1
}

impl Default for DynamicInternalUpstreamConfig {
    fn default() -> Self {
        Self {
            upstream_priority: 0,
            from: KeyGet::Header {
                name: "X-Backend-Target".to_string(),
            },
            extract: None,
            rules: None,
            on_missing: default_upstream_fallback(),
            on_no_match: default_upstream_fallback(),
            on_invalid: default_upstream_reject(),
            compiled_regex: None,
        }
    }
}

impl DynamicInternalUpstreamConfig {
    /// Pre-compile regex at parse time when fields are valid.
    /// Field-level errors are surfaced via the `PluginValidation` trait.
    pub fn validate(&mut self) {
        if self.check_fields().is_some() {
            return;
        }
        if let Some(ref extract) = self.extract {
            if let Ok(re) = regex::Regex::new(&extract.regex) {
                self.compiled_regex = Some(re);
            }
        }
    }

    /// Check all validation rules without mutating self.
    ///
    /// Returns `Some(error)` if any field is invalid, `None` if all checks pass.
    /// Used by both `validate()` and the `PluginValidation` trait impl.
    pub fn check_fields(&self) -> Option<String> {
        if let Some(ref extract) = self.extract {
            if let Err(e) = regex::Regex::new(&extract.regex) {
                return Some(format!("Invalid extract regex: {}", e));
            }
        }

        if let Some(ref rules) = self.rules {
            if rules.is_empty() {
                return Some("Rules list is empty; omit 'rules' for direct mode".to_string());
            }
            for (i, rule) in rules.iter().enumerate() {
                if rule.value.is_empty() {
                    return Some(format!("Rule[{}]: value cannot be empty", i));
                }
                if rule.backend_ref.name.is_empty() {
                    return Some(format!("Rule[{}]: backendRef.name cannot be empty", i));
                }
            }
        }

        None
    }

    /// Resolve routing key to target backend_ref name and optional namespace.
    ///
    /// In direct mode: routing_key is used directly as backend_ref name.
    /// In rules mode: first matching rule's backend_ref is returned.
    ///
    /// Returns None if no rule matches (rules mode only).
    pub fn resolve_target<'a>(&'a self, routing_key: &'a str) -> Option<(&'a str, Option<&'a str>)> {
        match &self.rules {
            None => {
                // Direct mode: routing key IS the backend_ref name
                Some((routing_key, None))
            }
            Some(rules) => {
                // Rules mode: find first matching rule
                for rule in rules {
                    if rule.value == routing_key {
                        return Some((&rule.backend_ref.name, rule.backend_ref.namespace.as_deref()));
                    }
                }
                None
            }
        }
    }
}

impl PluginValidation for DynamicInternalUpstreamConfig {
    fn validation_error(&self) -> Option<String> {
        self.check_fields()
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/resources/edgion_plugins/plugin_configs/dynamic_internal_upstream_test/validation_trait_tests.rs"]
mod validation_trait_tests;
