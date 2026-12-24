//! Cross-namespace authority for fixed LinkSys fields. Only the Controller
//! queries Grants. The Gateway checks the resulting owner and exact target
//! before lending a configuration to a runtime constructor or entry cache.
use super::owned::{topology_revision, OwnerSnapshot};
use super::plugin_fields::{supports_stage, visit_link_sys_fields, PluginStage};
use super::stream_plugin_fields::StreamConnectionRateLimitField;
use super::{GrantQuery, ObjectIdentity, ReferenceError};
use crate::{EdgionBackend, EdgionPlugins, EdgionStreamPlugins};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A deterministic, sparse transport projection. No entry means no foreign access.
/// The revision binds the projection to the actual kind, namespace, name, UID
/// and generation. It is a consistency check on trusted conf_sync data.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkSysGrants {
    owner_revision: String,
    targets: BTreeMap<String, BTreeMap<String, bool>>,
}

pub(crate) fn valid_component(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}

pub(crate) fn valid_key(value: &str) -> bool {
    target(None, value).is_ok()
}

pub(crate) fn valid_ascii_key(value: &str) -> bool {
    value.is_ascii() && valid_key(value)
}

pub(crate) fn valid_dsl_alias(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
}

fn target<'a>(namespace: Option<&'a str>, value: &'a str) -> Result<ObjectIdentity<'a>, ReferenceError> {
    let (namespace, name) = match namespace {
        Some(ns) if valid_dsl_alias(value) => (ns, value),
        Some(_) => return Err(ReferenceError::InvalidName),
        None => value.split_once('/').ok_or(ReferenceError::MissingNamespace)?,
    };
    // Preserve each field's own grammar, including non-DNS names. Never trim,
    // default or reinterpret a malformed key as a different authorized target.
    if !valid_component(namespace) {
        return Err(ReferenceError::InvalidNamespace);
    }
    if !valid_component(name) {
        return Err(ReferenceError::InvalidName);
    }
    Ok(ObjectIdentity::parsed_link_sys(namespace, name))
}

impl LinkSysGrants {
    pub(super) fn check(
        grants: Option<&Self>,
        owner: &OwnerSnapshot,
        namespace: Option<&str>,
        value: &str,
    ) -> Result<(), ReferenceError> {
        let source = owner.source()?;
        // DSL supplies the namespace separately. For a local reference the
        // validated owner settles authority. Leave alias errors to DSL validation
        // so both stages keep its diagnostics and invalid-update policy.
        if namespace.is_some() && namespace == source.scope().namespace() {
            return Ok(());
        }
        let target = target(namespace, value)?;
        if source.scope() == target.scope() {
            return Ok(());
        }
        let ns = target.scope().namespace().ok_or(ReferenceError::MissingNamespace)?;
        if grants.is_some_and(|g| {
            g.targets.get(ns).and_then(|names| names.get(target.name())) == Some(&true)
                && g.owner_revision == topology_revision(owner)
        }) {
            Ok(())
        } else {
            Err(ReferenceError::StaleBinding)
        }
    }

    fn bind(
        owner: &OwnerSnapshot,
        mut check: impl FnMut(GrantQuery<'_>) -> bool,
        visit: impl FnOnce(&mut dyn FnMut(Option<&str>, &str)),
    ) -> Option<Box<Self>> {
        let source = owner.source().ok()?;
        let mut targets = BTreeMap::<String, BTreeMap<String, bool>>::new();
        visit(&mut |namespace, value| {
            let Ok(target) = target(namespace, value) else { return };
            if source.scope() == target.scope() {
                return;
            }
            let Some(ns) = target.scope().namespace() else { return };
            targets
                .entry(ns.to_owned())
                .or_default()
                .entry(target.name().to_owned())
                .or_insert_with(|| check(GrantQuery::new(source, target)));
        });
        (!targets.is_empty()).then(|| {
            Box::new(Self {
                owner_revision: topology_revision(owner),
                targets,
            })
        })
    }

    fn denied(&self) -> Option<(&str, &str)> {
        self.targets.iter().find_map(|(ns, names)| {
            names
                .iter()
                .find_map(|(name, allowed)| (!allowed).then_some((ns.as_str(), name.as_str())))
        })
    }
}

/// Rebuild from authored fields on every reconciliation, never from an imported decision.
pub trait LinkSysConsumer {
    fn bind_link_sys_grants(&mut self, check: impl FnMut(GrantQuery<'_>) -> bool);
    fn denied_link_sys(&self) -> Option<(&str, &str)>;
}

macro_rules! consumer {
    ($kind:ident, |$owner:ident, $visit:ident| $body:block) => {
        impl LinkSysConsumer for $kind {
            fn bind_link_sys_grants(&mut self, check: impl FnMut(GrantQuery<'_>) -> bool) {
                self.spec.link_sys_grants = None;
                let $owner = &*self;
                let source = OwnerSnapshot::namespaced("edgion.io", stringify!($kind), &self.metadata);
                self.spec.link_sys_grants = LinkSysGrants::bind(&source, check, |$visit| $body);
            }

            fn denied_link_sys(&self) -> Option<(&str, &str)> {
                self.spec
                    .link_sys_grants
                    .as_deref()
                    .and_then(LinkSysGrants::denied)
            }
        }
    };
}

consumer!(EdgionPlugins, |owner, visit| {
    for entry in owner.spec.request_plugins.iter().flatten() {
        if entry.enable && supports_stage(PluginStage::Request, &entry.plugin) {
            visit_link_sys_fields(&entry.plugin, visit);
        }
    }
    for entry in owner.spec.upstream_response_plugins.iter().flatten() {
        if entry.enable && supports_stage(PluginStage::Response, &entry.plugin) {
            visit_link_sys_fields(&entry.plugin, visit);
        }
    }
});

consumer!(EdgionStreamPlugins, |owner, visit| {
    for (index, _) in owner.spec.plugins.iter().flatten().enumerate() {
        if let Some(key) =
            StreamConnectionRateLimitField::from_plugins(owner, index).and_then(|field| field.active_redis())
        {
            visit(None, key);
        }
    }
});

consumer!(EdgionBackend, |owner, visit| {
    if let Some(key) = owner
        .spec
        .ai
        .credential_pool
        .redis_ref
        .as_deref()
        .filter(|key| key.is_ascii())
    {
        visit(None, key);
    }
});
