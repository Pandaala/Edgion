//! Projects Gateway-attached resources into one dedicated data-plane process.

use edgion_resources::resources::refs::gateway_process_locator::GatewayProcessLocator;
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use edgion_common::conf_sync::traits::ConfHandler;
use edgion_resources::prelude_resources::{EdgionAcme, EdgionTls, GRPCRoute, HTTPRoute, TCPRoute, TLSRoute, UDPRoute};
use edgion_resources::resources::common::{ParentReference, RouteListenerAttachment};

use edgion_resources::resources::route_delegation::{classify_parent_refs, ParentRefShape, RouteKindName};

pub(super) trait ScopedResource: Clone + Send + Sync + 'static {
    fn project_for_gateway(&self, scope: &str) -> Option<Self>;
    fn project_for_shared(&self, dedicated: &HashSet<String>) -> Option<Self>;
}

pub(super) trait RefreshShared: Send + Sync {
    fn refresh(&self);
}

#[derive(Default)]
pub(crate) struct SharedScopeRegistry {
    dedicated: RwLock<HashSet<String>>,
    active: RwLock<bool>,
    handlers: RwLock<Vec<Weak<dyn RefreshShared>>>,
}

impl SharedScopeRegistry {
    pub(crate) fn snapshot(&self) -> HashSet<String> {
        self.dedicated.read().clone()
    }

    pub(crate) fn replace(&self, dedicated: HashSet<String>) {
        if *self.dedicated.read() == dedicated {
            return;
        }
        *self.dedicated.write() = dedicated;
        for handler in self.handlers.read().iter().filter_map(Weak::upgrade) {
            handler.refresh();
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        *self.active.read()
    }

    pub(crate) fn set_active(&self, active: bool) {
        if *self.active.read() == active {
            return;
        }
        *self.active.write() = active;
        for handler in self.handlers.read().iter().filter_map(Weak::upgrade) {
            handler.refresh();
        }
    }
}

pub(super) struct ScopedHandler<T> {
    inner: Box<dyn ConfHandler<T> + Send + Sync>,
    scope: Option<String>,
    shared: Arc<SharedScopeRegistry>,
    source: RwLock<HashMap<String, Arc<T>>>,
    publication: Mutex<()>,
}

impl<T: ScopedResource> ScopedHandler<T> {
    pub(super) fn wrap(
        inner: Box<dyn ConfHandler<T> + Send + Sync>,
        scope: Option<String>,
        shared: Arc<SharedScopeRegistry>,
    ) -> Box<dyn ConfHandler<T> + Send + Sync> {
        let handler = Arc::new(Self {
            inner,
            scope,
            shared: Arc::clone(&shared),
            source: RwLock::new(HashMap::new()),
            publication: Mutex::new(()),
        });
        let refresh: Arc<dyn RefreshShared> = handler.clone();
        shared.handlers.write().push(Arc::downgrade(&refresh));
        Box::new(handler)
    }

    fn project(&self, data: &HashMap<String, Arc<T>>) -> HashMap<String, Arc<T>> {
        match self.scope.as_deref() {
            Some(scope) if self.shared.is_active() => project_gateway(data, scope),
            Some(_) => HashMap::new(),
            None => project_shared(data, &self.shared.snapshot()),
        }
    }
}

impl<T: ScopedResource> RefreshShared for ScopedHandler<T> {
    fn refresh(&self) {
        let _publication = self.publication.lock();
        let source = self.source.read();
        let projected = self.project(&source);
        self.inner.full_set(&projected);
    }
}

fn project_gateway<T: ScopedResource>(data: &HashMap<String, Arc<T>>, scope: &str) -> HashMap<String, Arc<T>> {
    data.iter()
        .filter_map(|(key, resource)| {
            resource
                .project_for_gateway(scope)
                .map(|value| (key.clone(), Arc::new(value)))
        })
        .collect()
}

fn project_shared<T: ScopedResource>(
    data: &HashMap<String, Arc<T>>,
    dedicated: &HashSet<String>,
) -> HashMap<String, Arc<T>> {
    data.iter()
        .filter_map(|(key, resource)| {
            resource
                .project_for_shared(dedicated)
                .map(|value| (key.clone(), Arc::new(value)))
        })
        .collect()
}

impl<T: ScopedResource> ConfHandler<T> for ScopedHandler<T> {
    fn full_set(&self, data: &HashMap<String, Arc<T>>) {
        self.full_set_after_deletes(data, &|_| false);
    }

    fn full_set_after_deletes(&self, data: &HashMap<String, Arc<T>>, was_deleted: &dyn Fn(&str) -> bool) {
        let _publication = self.publication.lock();
        *self.source.write() = data.clone();
        let projected = self.project(data);
        self.inner.full_set_after_deletes(&projected, was_deleted);
    }

    fn partial_update(
        &self,
        add: HashMap<String, Arc<T>>,
        update: HashMap<String, Arc<T>>,
        mut remove: HashSet<String>,
    ) {
        let _publication = self.publication.lock();
        let Some(scope) = self.scope.as_deref() else {
            {
                let mut source = self.source.write();
                for (key, value) in add.iter().chain(update.iter()) {
                    source.insert(key.clone(), Arc::clone(value));
                }
                for key in &remove {
                    source.remove(key);
                }
            }
            let dedicated = self.shared.snapshot();
            let mut project = |data: HashMap<String, Arc<T>>| {
                data.into_iter()
                    .filter_map(|(key, resource)| match resource.project_for_shared(&dedicated) {
                        Some(value) => Some((key, Arc::new(value))),
                        None => {
                            remove.insert(key);
                            None
                        }
                    })
                    .collect()
            };
            let add = project(add);
            let update = project(update);
            self.inner.partial_update(add, update, remove);
            return;
        };
        {
            let mut source = self.source.write();
            for (key, value) in add.iter().chain(update.iter()) {
                source.insert(key.clone(), Arc::clone(value));
            }
            for key in &remove {
                source.remove(key);
            }
        }
        if !self.shared.is_active() {
            self.inner.partial_update(
                HashMap::new(),
                HashMap::new(),
                add.keys().chain(update.keys()).cloned().chain(remove).collect(),
            );
            return;
        }
        let mut project = |data: HashMap<String, Arc<T>>| {
            data.into_iter()
                .filter_map(|(key, resource)| match resource.project_for_gateway(scope) {
                    Some(resource) => Some((key, Arc::new(resource))),
                    None => {
                        remove.insert(key);
                        None
                    }
                })
                .collect()
        };
        let add = project(add);
        let update = project(update);
        self.inner.partial_update(add, update, remove);
    }
}

fn parent_matches(parent: &ParentReference, route_namespace: &str, scope: &str) -> bool {
    let Ok(Some(locator)) = GatewayProcessLocator::from_process(Some(scope), None) else {
        return false;
    };
    parent.group.as_deref().unwrap_or("gateway.networking.k8s.io") == "gateway.networking.k8s.io"
        && parent.kind.as_deref().unwrap_or("Gateway") == "Gateway"
        && parent.namespace.as_deref().unwrap_or(route_namespace) == locator.namespace()
        && parent.name == locator.name()
}

fn retain_parent_refs(parent_refs: &mut Option<Vec<ParentReference>>, route_namespace: &str, scope: &str) -> bool {
    let Some(parent_refs) = parent_refs.as_mut() else {
        return false;
    };
    parent_refs.retain(|parent| parent_matches(parent, route_namespace, scope));
    !parent_refs.is_empty()
}

fn retain_shared_parents(
    parent_refs: &mut Option<Vec<ParentReference>>,
    namespace: &str,
    dedicated: &HashSet<String>,
) -> bool {
    let Some(parents) = parent_refs.as_mut() else {
        return false;
    };
    parents.retain(|parent| {
        if parent.group.as_deref().unwrap_or("gateway.networking.k8s.io") != "gateway.networking.k8s.io"
            || parent.kind.as_deref().unwrap_or("Gateway") != "Gateway"
        {
            return true;
        }
        let key = format!("{}/{}", parent.namespace.as_deref().unwrap_or(namespace), parent.name);
        !dedicated.contains(&key)
    });
    !parents.is_empty()
}

// Classify before filtering. Removing a Gateway parent from an invalid
// mixed declaration must never turn it into a valid delegation child.
fn project_route_parents(
    refs: &mut Option<Vec<ParentReference>>,
    namespace: &str,
    kind: RouteKindName,
    retain_root: impl FnOnce(&mut Option<Vec<ParentReference>>) -> bool,
) -> bool {
    match classify_parent_refs(refs.as_deref(), namespace, kind) {
        ParentRefShape::Root => retain_root(refs),
        // Children have no direct Gateway attachment. The delegation builder
        // checks the accepted parent keys before publishing their subtrees.
        ParentRefShape::Child(_) => true,
        ParentRefShape::Invalid(_) | ParentRefShape::None => false,
    }
}

macro_rules! impl_http_route_scope {
    ($ty:ident) => {
        impl ScopedResource for $ty {
            fn project_for_shared(&self, dedicated: &HashSet<String>) -> Option<Self> {
                let mut projected = self.clone();
                let namespace = self.metadata.namespace.as_deref().unwrap_or("default");
                project_route_parents(
                    &mut projected.spec.parent_refs,
                    namespace,
                    RouteKindName::$ty,
                    |refs| retain_shared_parents(refs, namespace, dedicated),
                )
                .then_some(projected)
            }
            fn project_for_gateway(&self, scope: &str) -> Option<Self> {
                let mut projected = self.clone();
                let namespace = self.metadata.namespace.as_deref().unwrap_or("default");
                project_route_parents(
                    &mut projected.spec.parent_refs,
                    namespace,
                    RouteKindName::$ty,
                    |refs| retain_parent_refs(refs, namespace, scope),
                )
                .then_some(projected)
            }
        }
    };
}

impl_http_route_scope!(HTTPRoute);
impl_http_route_scope!(GRPCRoute);

fn retain_listener_keys<T>(
    entries: &mut Option<Vec<T>>,
    attachment: fn(&T) -> &RouteListenerAttachment,
    keep: impl Fn(&str) -> bool,
) -> Option<Vec<edgion_resources::ListenerKey>> {
    let entries = entries.as_mut()?;
    entries.retain(|entry| {
        let listener = attachment(entry);
        keep(&format!("{}/{}", listener.gateway_namespace, listener.gateway_name))
    });
    if entries.is_empty() {
        return None;
    }
    let mut keys: Vec<_> = entries
        .iter()
        .map(|entry| attachment(entry).listener_key.clone())
        .collect();
    keys.sort();
    keys.dedup();
    Some(keys)
}

macro_rules! impl_listener_attachment_scope {
    ($ty:ty, $attachment:expr) => {
        impl ScopedResource for $ty {
            fn project_for_shared(&self, dedicated: &HashSet<String>) -> Option<Self> {
                let mut projected = self.clone();
                let namespace = self.metadata.namespace.as_deref().unwrap_or("default");
                if !retain_shared_parents(&mut projected.spec.parent_refs, namespace, dedicated) {
                    return None;
                }
                let keys = retain_listener_keys(
                    &mut projected.spec.resolved_listener_attachments,
                    $attachment,
                    |key| !dedicated.contains(key),
                )?;
                projected.spec.resolved_listeners = Some(keys);
                Some(projected)
            }
            fn project_for_gateway(&self, scope: &str) -> Option<Self> {
                let mut projected = self.clone();
                let namespace = self.metadata.namespace.as_deref().unwrap_or("default");
                if !retain_parent_refs(&mut projected.spec.parent_refs, namespace, scope) {
                    return None;
                }
                let keys = retain_listener_keys(
                    &mut projected.spec.resolved_listener_attachments,
                    $attachment,
                    |key| key == scope,
                )?;
                projected.spec.resolved_listeners = Some(keys);
                Some(projected)
            }
        }
    };
}

impl_listener_attachment_scope!(TCPRoute, |attachment| attachment);
impl_listener_attachment_scope!(UDPRoute, |attachment| attachment);
impl_listener_attachment_scope!(EdgionTls, |grant| &grant.attachment);

impl ScopedResource for TLSRoute {
    fn project_for_shared(&self, dedicated: &HashSet<String>) -> Option<Self> {
        let mut projected = self.clone();
        let namespace = self.metadata.namespace.as_deref().unwrap_or("default");
        if !retain_shared_parents(&mut projected.spec.parent_refs, namespace, dedicated) {
            return None;
        }
        let listeners = projected.spec.resolved_listeners.as_mut()?;
        listeners.retain(|listener| {
            !dedicated.contains(&format!("{}/{}", listener.gateway_namespace, listener.gateway_name))
        });
        (!listeners.is_empty()).then_some(projected)
    }
    fn project_for_gateway(&self, scope: &str) -> Option<Self> {
        let mut projected = self.clone();
        let namespace = self.metadata.namespace.as_deref().unwrap_or("default");
        if !retain_parent_refs(&mut projected.spec.parent_refs, namespace, scope) {
            return None;
        }
        let listeners = projected.spec.resolved_listeners.as_mut()?;
        listeners.retain(|listener| format!("{}/{}", listener.gateway_namespace, listener.gateway_name) == scope);
        (!listeners.is_empty()).then_some(projected)
    }
}

impl ScopedResource for EdgionAcme {
    fn project_for_shared(&self, dedicated: &HashSet<String>) -> Option<Self> {
        let mut projected = self.clone();
        let attachments = projected.spec.resolved_listener_attachments.as_mut()?;
        attachments.retain(|attachment| {
            !dedicated.contains(&format!("{}/{}", attachment.gateway_namespace, attachment.gateway_name))
        });
        (!attachments.is_empty()).then_some(projected)
    }
    fn project_for_gateway(&self, scope: &str) -> Option<Self> {
        let mut projected = self.clone();
        let attachments = projected.spec.resolved_listener_attachments.as_mut()?;
        attachments
            .retain(|attachment| format!("{}/{}", attachment.gateway_namespace, attachment.gateway_name) == scope);
        (!attachments.is_empty()).then_some(projected)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/conf_sync/conf_client/scoped_handler_test.rs"]
mod tests;
