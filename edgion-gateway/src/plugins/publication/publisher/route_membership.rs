//! Route contributions to a GatewayClass and its immutable rule admission table.

use std::collections::HashMap;
use std::sync::Arc;

use super::{
    rule_admission, EdgionPlugins, HTTPRoute, ListenerKey, PluginPublication, PluginScope, RouteInput, RouteKind,
    StreamStages,
};

#[derive(Default)]
pub(super) struct RouteDelta {
    pub(super) removed: Vec<RouteInput>,
    pub(super) added: Vec<RouteInput>,
}

/// Serving contributions from all route families. Only HTTP watch deltas
/// patch these counts; topology changes rebuild them from the owned sources.
#[derive(Default)]
pub(super) struct ClassRoutes {
    pub(super) http_refs: HashMap<String, usize>,
    http: HashMap<usize, Arc<HTTPRoute>>,
    pub(super) stream: HashMap<String, StreamStages>,
}

impl ClassRoutes {
    fn add(&mut self, input: &RouteInput) {
        for key in &input.http_keys {
            *self.http_refs.entry(key.clone()).or_default() += 1;
        }
        if let Some(key) = input.stream_key.as_ref().filter(|key| !key.is_empty()) {
            self.stream.entry(key.clone()).or_default().extend(input.stages);
        }
        if let Some(route) = &input.http_route {
            self.http.insert(Arc::as_ptr(route) as usize, Arc::clone(route));
        }
    }

    fn remove_http(&mut self, input: &RouteInput) {
        for key in &input.http_keys {
            let count = self.http_refs.get_mut(key).expect("published route reference");
            *count -= 1;
            if *count == 0 {
                self.http_refs.remove(key);
            }
        }
        if let Some(route) = &input.http_route {
            self.http.remove(&(Arc::as_ptr(route) as usize));
        }
    }
}

pub(super) fn update_public_owners(
    owners: &mut HashMap<ListenerKey, HashMap<String, usize>>,
    input: &RouteInput,
    publication: &PluginPublication,
    add: bool,
) {
    let Some(route) = &input.http_route else { return };
    let source = Arc::as_ptr(route) as usize;
    for (listener, owner) in input.granted_listeners(&publication.topology.indices, |key| {
        publication
            .gateways
            .get(key)
            .and_then(|gateway| gateway.scope.rules.get(&source))
            .is_some_and(|gate| gate.public_get)
    }) {
        if add {
            *owners
                .entry(listener.clone())
                .or_default()
                .entry(owner.to_owned())
                .or_default() += 1;
        } else {
            let counts = owners.get_mut(listener).expect("published public listener");
            let count = counts.get_mut(owner).expect("published public owner");
            *count -= 1;
            if *count == 0 {
                counts.remove(owner);
            }
            if counts.is_empty() {
                owners.remove(listener);
            }
        }
    }
}

pub(super) struct RuleEdits<'a> {
    unchanged: bool,
    pub(super) same_demand: bool,
    delta: bool,
    changed: Vec<&'a Arc<HTTPRoute>>,
    dropped: Vec<usize>,
}

impl ClassRoutes {
    pub(super) fn update<'a>(
        &mut self,
        delta: Option<&'a RouteDelta>,
        inputs: &HashMap<(RouteKind, String), RouteInput>,
        contributes: impl Fn(&RouteInput) -> bool,
        old_scope: Option<&Arc<PluginScope>>,
    ) -> RuleEdits<'a> {
        let mut changed = Vec::new();
        let mut dropped = Vec::new();
        let mut same_demand = false;
        let same_routes = if let Some(delta) = delta {
            // Inspect only keys in this delta. Counts can drop to zero and
            // recover within the batch without changing published demand.
            let mut prior_keys = HashMap::new();
            for old in delta.removed.iter().filter(|old| contributes(old)) {
                for key in &old.http_keys {
                    prior_keys
                        .entry(key)
                        .or_insert_with(|| self.http_refs.contains_key(key));
                }
                self.remove_http(old);
                if let Some(route) = &old.http_route {
                    dropped.push(Arc::as_ptr(route) as usize);
                }
            }
            for new in delta.added.iter().filter(|new| contributes(new)) {
                for key in &new.http_keys {
                    prior_keys
                        .entry(key)
                        .or_insert_with(|| self.http_refs.contains_key(key));
                }
                self.add(new);
                if let Some(route) = &new.http_route {
                    changed.push(route);
                }
            }
            same_demand = prior_keys
                .into_iter()
                .all(|(key, existed)| self.http_refs.contains_key(key) == existed);
            dropped.retain(|ptr| !self.http.contains_key(ptr));
            changed.retain(|route| {
                !old_scope.is_some_and(|scope| scope.rules.contains_key(&(Arc::as_ptr(route) as usize)))
            });
            dropped.is_empty() && changed.is_empty()
        } else {
            let old = std::mem::take(self);
            for route in inputs.values().filter(|route| contributes(route)) {
                self.add(route);
            }
            old.http.len() == self.http.len() && old.http.keys().all(|ptr| self.http.contains_key(ptr))
        };
        RuleEdits {
            unchanged: same_routes,
            same_demand,
            delta: delta.is_some(),
            changed,
            dropped,
        }
    }

    pub(super) fn reuse_scope(
        &self,
        previous: &Arc<PluginScope>,
        edits: RuleEdits<'_>,
        sources: &HashMap<String, Arc<EdgionPlugins>>,
    ) -> Arc<PluginScope> {
        if edits.unchanged || !previous.available {
            return Arc::clone(previous);
        }
        let mut scope = previous.as_ref().clone();
        self.publish_rules(&mut scope, Some(previous), edits, sources);
        Arc::new(scope)
    }

    pub(super) fn publish_rules(
        &self,
        scope: &mut PluginScope,
        previous: Option<&Arc<PluginScope>>,
        edits: RuleEdits<'_>,
        sources: &HashMap<String, Arc<EdgionPlugins>>,
    ) {
        if let Some(previous) = previous.filter(|_| edits.delta) {
            scope.rules = previous.rules.clone();
            for ptr in edits.dropped {
                scope.rules.remove_mut(&ptr);
            }
            for route in edits.changed {
                scope
                    .rules
                    .insert_mut(Arc::as_ptr(route) as usize, rule_admission(route, scope, sources));
            }
        } else {
            scope.rules = rpds::HashTrieMapSync::new_sync();
            for (ptr, route) in &self.http {
                scope.rules.insert_mut(*ptr, rule_admission(route, scope, sources));
            }
        }
    }
}
