//! Immutable HTTP plugin source and its bounded, demand-owned constructor cache.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use edgion_resources::resources::edgion_plugins::{duplicate_alias_error, EdgionPlugin, EdgionPlugins};
use edgion_resources::resources::plugin_policy::{CompiledPluginPolicy, PluginFamily, PluginPolicyAction};

use super::plugin_store::{clone_for_compilation, compile_plugins_with_paths, CompiledPlugins};
use crate::plugins::runtime::entry_bundle::{EntryCache, EntryDemand, EntrySlot, EntryStage};

/// A generation's enabled slots in a class, with restrictions in source order.
#[derive(Default)]
struct ClassEntries {
    permitted: EntryDemand,
    actions: Vec<(&'static str, PluginPolicyAction)>,
}

impl ClassEntries {
    fn prepare(source: &EdgionPlugins, policy: Option<&CompiledPluginPolicy>) -> Self {
        let mut entries = Self::default();
        macro_rules! collect {
            ($list:expr, $stage:ident) => {
                for (index, entry) in $list.iter().flatten().enumerate().filter(|(_, e)| e.is_enabled()) {
                    let name = entry.plugin.policy_type_name();
                    if let Some(action) = policy.and_then(|p| p.action_for(PluginFamily::Http, name)) {
                        entries.actions.push((name, action));
                    } else {
                        entries.permitted.insert(EntrySlot {
                            stage: EntryStage::$stage,
                            index,
                        });
                    }
                }
            };
        }
        collect!(source.spec.request_plugins, Request);
        collect!(source.spec.upstream_response_filter_plugins, ResponseFilter);
        collect!(source.spec.upstream_response_body_filter_plugins, ResponseBody);
        collect!(source.spec.upstream_response_plugins, Response);
        if source.spec.waf.is_some() {
            entries.permitted.insert(EntrySlot {
                stage: EntryStage::Waf,
                index: 0,
            });
        }
        entries
    }
}

/// Slots never cross this immutable source boundary. Policy edits reuse this
/// owner; source replacement creates another owner, even for the same key.
pub(crate) struct PluginGeneration {
    source: EdgionPlugins,
    alias_errors: Vec<(EntrySlot, String)>,
    cache: EntryCache,
    unrestricted: ClassEntries,
    exceptions: Option<HashMap<String, ClassEntries>>,
}

impl PluginGeneration {
    pub(crate) fn from_source(source: &EdgionPlugins) -> Self {
        Self::new(clone_for_compilation(source, |_| true))
    }

    pub fn new(mut source: EdgionPlugins) -> Self {
        let mut cache = EntryCache::default();
        cache.prepare_request_outcomes(source.spec.request_plugins.as_deref().unwrap_or_default(), 0);
        let mut alias_errors = Vec::new();
        macro_rules! prepare {
            ($entries:expr, $stage:ident, $label:literal) => {
                if let Some(entries) = $entries.as_mut() {
                    let mut aliases = HashSet::new();
                    for (index, entry) in entries.iter_mut().enumerate() {
                        if !entry.is_enabled() || entry.plugin.is_non_executable() || entry.alias.is_none() {
                            continue;
                        }
                        if let EdgionPlugin::Wasm(config) = &entry.plugin {
                            // Admission rejects these entries before alias validation. A
                            // policy masking the rejected entry must not rename its sibling.
                            if EntryStage::$stage != EntryStage::Request || config.validate().is_err() {
                                continue;
                            }
                        }
                        let error = entry
                            .validate_alias()
                            .or_else(|| duplicate_alias_error(&mut aliases, entry.alias.as_deref()));
                        if let Some(error) = error {
                            alias_errors.push((
                                EntrySlot {
                                    stage: EntryStage::$stage,
                                    index,
                                },
                                format!("{}[{}] ({}): {}", $label, index, entry.plugin.type_name(), error),
                            ));
                            entry.alias = None;
                        }
                    }
                }
            };
        }
        prepare!(source.spec.request_plugins, Request, "requestPlugins");
        prepare!(
            source.spec.upstream_response_filter_plugins,
            ResponseFilter,
            "responseHeaderPlugins"
        );
        prepare!(
            source.spec.upstream_response_body_filter_plugins,
            ResponseBody,
            "responseBodyPlugins"
        );
        prepare!(source.spec.upstream_response_plugins, Response, "asyncResponsePlugins");
        Self {
            unrestricted: ClassEntries::prepare(&source, None),
            exceptions: None,
            source,
            alias_errors,
            cache,
        }
    }

    pub fn source(&self) -> &EdgionPlugins {
        &self.source
    }

    /// Refresh policy metadata only. Runtime constructors require actual attachment demand.
    pub fn set_class_policy(&mut self, class: &str, policy: Option<&CompiledPluginPolicy>) {
        if let Some(policy) = policy {
            let entries = ClassEntries::prepare(&self.source, Some(policy));
            if !entries.actions.is_empty() {
                self.exceptions
                    .get_or_insert_with(HashMap::new)
                    .insert(class.to_owned(), entries);
                return;
            }
        }
        if let Some(exceptions) = &mut self.exceptions {
            exceptions.remove(class);
            if exceptions.is_empty() {
                self.exceptions = None;
            }
        }
    }

    fn class_entries(&self, class: &str) -> &ClassEntries {
        self.exceptions
            .as_ref()
            .and_then(|entries| entries.get(class))
            .unwrap_or(&self.unrestricted)
    }

    pub fn permitted(&self, class: &str) -> &EntryDemand {
        &self.class_entries(class).permitted
    }

    pub fn actions(&self, class: &str) -> &[(&'static str, PluginPolicyAction)] {
        &self.class_entries(class).actions
    }

    /// Retained candidates also enforce the current source's restrictions and path policy.
    pub fn compile_for_class_with_paths(
        &mut self,
        class: &str,
        extra_actions: &[(&'static str, PluginPolicyAction)],
        paths: &edgion_resources::path_normalization::PathNormalizationConfig,
    ) -> Arc<CompiledPlugins> {
        let entries = self.class_entries(class);
        let needed = &entries.permitted;
        let mut effective = clone_for_compilation(&self.source, |index| {
            needed.contains(&EntrySlot {
                stage: EntryStage::Request,
                index,
            })
        });
        let mut actions = extra_actions.to_vec();
        actions.extend_from_slice(&entries.actions);
        let mut bypassed = HashSet::new();
        actions.retain(|(name, action)| *action != PluginPolicyAction::Bypass || bypassed.insert(*name));
        macro_rules! mask {
            ($list:expr, $stage:ident) => {
                for (index, entry) in $list.iter_mut().flatten().enumerate() {
                    if !needed.contains(&EntrySlot {
                        stage: EntryStage::$stage,
                        index,
                    }) {
                        entry.enable = false;
                    }
                }
            };
        }
        mask!(effective.spec.request_plugins, Request);
        mask!(effective.spec.upstream_response_filter_plugins, ResponseFilter);
        mask!(effective.spec.upstream_response_body_filter_plugins, ResponseBody);
        mask!(effective.spec.upstream_response_plugins, Response);
        let errors = self
            .alias_errors
            .iter()
            .filter(|(slot, _)| needed.contains(slot))
            .map(|(_, error)| error.clone())
            .collect();
        compile_plugins_with_paths(&effective, &mut self.cache, &actions, errors, paths)
    }

    /// Clear publisher-owned strong references after all active scopes have
    /// contributed demand. In-flight runtime Arcs retain their own filters.
    pub fn release_unneeded_entries(&mut self, needed: &EntryDemand) {
        self.cache.release_unneeded_entries(needed);
    }

    /// Invalidate successes and rejected constructors, including retained
    /// generations. Leave unrelated stateful filters and alias bindings intact.
    pub(crate) fn invalidate_outbound_tls(&mut self) -> bool {
        use edgion_resources::resources::refs::plugin_fields::PreparedPluginReferences;
        let prepared = PreparedPluginReferences::from_plugins(&self.source);
        let Ok(bindings) = prepared.bind(&self.source) else {
            return false;
        };
        let mut affected = false;
        for (index, entry) in bindings.request_entries().enumerate() {
            if !entry.is_enabled()
                || matches!(entry.config(), EdgionPlugin::LdapAuth(config) if !config.ldaps && !config.start_tls)
            {
                continue;
            }
            if entry
                .outbound_tls_selection()
                .is_ok_and(|selection| selection.inherits_defaults())
            {
                self.cache.remove_request(index);
                affected = true;
            }
        }
        affected
    }

    pub fn cached_entry_count(&self) -> usize {
        self.cache.len()
    }

    pub fn cached_entry_keys(&self) -> impl Iterator<Item = EntrySlot> + '_ {
        self.cache.keys()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugins/http/plugin_generation_test.rs"]
mod tests;
