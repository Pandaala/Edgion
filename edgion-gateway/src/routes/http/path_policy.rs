//! Bind immutable route matchers to the EGC at listener publication.
//! A non-default policy can change literal routes, never runtime ownership.

use super::conf_handler_impl::{build_route_rules, hostname_table_or_fail_closed};
use super::routes_mgr::{DomainRouteRules, RouteRules};
use super::HttpRouteRuleUnit;
use crate::routes::delegation::{DelegationSlot, DelegationSlotTable};
use edgion_resources::path_normalization::PathNormalizationConfig;
use edgion_resources::resources::route_delegation::{
    delegation_target_of_http_rule, key_for, DelegationKey, RouteKindName,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

/// One slot generation per active literal policy. Keep weak links from the
/// source generation so old listeners can release the graph independently.
#[derive(Default)]
pub(super) struct DelegationGeneration {
    pub(super) slots: Arc<DelegationSlotTable<RouteRules>>,
    bindings: Mutex<HashMap<PathNormalizationConfig, Weak<DelegationGeneration>>>,
}

impl DelegationGeneration {
    /// Child-only edits touch only already-bound targets. Prepare newly
    /// reachable descendants before making a replaced subtree reachable.
    pub(super) fn publish(&self, key: &DelegationKey, subtree: Option<Arc<RouteRules>>) {
        let mut bindings = self.bindings.lock();
        bindings.retain(|cfg, weak| {
            let Some(graph) = weak.upgrade() else { return false };
            if let Some(slot) = graph.slots.get(key) {
                let mut binder = Binder::new(cfg, Some(&graph));
                let bound = subtree.as_ref().and_then(|group| binder.bind_group(group));
                binder.finish();
                slot.store(bound);
            }
            true
        });
        self.slots.get_or_create(key).store(subtree);
    }

    pub(super) fn retain_referenced(&self, keys: &[DelegationKey]) {
        let mut bindings = self.bindings.lock();
        bindings.retain(|_, weak| {
            let Some(graph) = weak.upgrade() else { return false };
            graph.slots.retain_referenced(keys);
            true
        });
        self.slots.retain_referenced(keys);
    }
}

/// Only the cold binding path follows edges. Creating a target slot before
/// visiting it deduplicates diamonds and cycles without recursive descent.
struct Binder<'a> {
    cfg: &'a PathNormalizationConfig,
    graph: Option<&'a DelegationGeneration>,
    pending: Vec<(Arc<DelegationSlot<RouteRules>>, Arc<RouteRules>)>,
}

impl<'a> Binder<'a> {
    fn new(cfg: &'a PathNormalizationConfig, graph: Option<&'a DelegationGeneration>) -> Self {
        Self {
            cfg,
            graph,
            pending: Vec::new(),
        }
    }

    fn finish(mut self) {
        while let Some((slot, source)) = self.pending.pop() {
            slot.store(self.bind_group(&source));
        }
    }

    fn bind_unit(&mut self, source: &Arc<HttpRouteRuleUnit>) -> Option<Arc<HttpRouteRuleUnit>> {
        // Read the original match, even when the default policy would have
        // destroyed delimiters or parameters the new policy retains.
        let info = &source.matched_info;
        let replacement = source
            .rule
            .matches
            .as_ref()
            .and_then(|matches| matches.get(info.match_id))
            .and_then(|authored| authored.normalized_path_value(self.cfg))
            .filter(|path| info.m.path.as_ref().and_then(|p| p.value.as_deref()) != Some(path.as_ref()));
        if replacement.is_none() && source.delegate.is_none() {
            return Some(Arc::clone(source));
        }
        let mut unit = (**source).clone();
        if let Some(path) = replacement {
            unit.matched_info.m.path.as_mut()?.value = Some(path.into_owned());
        }
        if let Some(original) = &source.delegate {
            let target = delegation_target_of_http_rule(&source.rule, &info.rsc.ns)?.ok()?;
            let key = key_for(RouteKindName::HTTPRoute, &info.rsc.ns, &info.rsc.name, &target);
            let slots = &self.graph?.slots;
            unit.delegate = Some(slots.get(&key).unwrap_or_else(|| {
                let slot = slots.get_or_create(&key);
                if let Some(subtree) = original.load() {
                    self.pending.push((Arc::clone(&slot), subtree));
                }
                slot
            }));
        }
        Some(Arc::new(unit))
    }

    fn bind_group(&mut self, group: &Arc<RouteRules>) -> Option<Arc<RouteRules>> {
        let mut changed = false;
        let mut bind = |unit: &Arc<HttpRouteRuleUnit>| {
            let bound = self.bind_unit(unit)?;
            changed |= !Arc::ptr_eq(unit, &bound);
            Some(bound)
        };
        let normal = group
            .route_rules_list
            .iter()
            .map(&mut bind)
            .collect::<Option<Vec<_>>>()?;
        let regex = group.regex_routes.iter().map(&mut bind).collect::<Option<Vec<_>>>()?;
        if !changed {
            return Some(Arc::clone(group));
        }
        build_route_rules("path-policy", (normal, regex))
    }
}

/// The publisher supplies a previous binding only when its policy matches.
/// A route delta can therefore preserve every unchanged hostname group.
pub(crate) fn bind_path_policy(
    table: &Arc<DomainRouteRules>,
    cfg: &PathNormalizationConfig,
    previous: Option<&Arc<DomainRouteRules>>,
) -> Arc<DomainRouteRules> {
    // Forwarding and rejection alone do not require a second routing graph.
    let cfg = &cfg.literal_policy();
    if *cfg == PathNormalizationConfig::default() || table.hostname_build_failed {
        return Arc::clone(table);
    }
    let prior = previous.and_then(|bound| bound.path_source.as_ref().map(|source| (bound, source)));
    if let Some((bound, source)) = prior {
        if Arc::ptr_eq(table, source) {
            return Arc::clone(bound);
        }
    }
    // Only delegating listeners need to serialize their first binding with
    // child edits. Neither path acquires the rebuild lock or publisher gate
    // while holding the generation lock.
    let mut bindings = table
        .delegation_generation
        .as_ref()
        .map(|generation| generation.bindings.lock());
    let graph = bindings.as_mut().map(|policies| {
        policies.retain(|_, graph| graph.strong_count() != 0);
        let weak = policies.entry(*cfg).or_default();
        weak.upgrade().unwrap_or_else(|| {
            let graph = Arc::new(DelegationGeneration::default());
            *weak = Arc::downgrade(&graph);
            graph
        })
    });
    let mut binder = Binder::new(cfg, graph.as_deref());
    let mut reuse = |group: &Arc<RouteRules>, old: Option<(&Arc<RouteRules>, &Arc<RouteRules>)>| {
        if let Some((bound, source)) = old {
            if Arc::ptr_eq(group, source) {
                return Some(Arc::clone(bound));
            }
        }
        binder.bind_group(group)
    };
    let mut groups = HashMap::with_capacity(table.hosts.len());
    for (pattern, group) in table.hosts.groups() {
        let old = prior.and_then(|(bound, source)| bound.hosts.get(pattern).zip(source.hosts.get(pattern)));
        if let Some(group) = reuse(group, old) {
            groups.insert(pattern.clone(), group);
        }
    }
    let catch_all = table.catch_all_routes.as_ref().and_then(|group| {
        let old =
            prior.and_then(|(bound, source)| bound.catch_all_routes.as_ref().zip(source.catch_all_routes.as_ref()));
        reuse(group, old)
    });
    binder.finish();
    drop(bindings);
    let mut bound = hostname_table_or_fail_closed(table.hosts.with_groups(groups), catch_all, table.hosts.len());
    bound.path_source = Some(Arc::clone(table));
    bound.delegation_generation = graph;
    Arc::new(bound)
}
