//! Synchronous owning loans for standalone HTTP and Stream IpList fields.
use super::config_data_fields::{ConfigDataField, StreamConfigDataEntry};
use super::owned::{FieldContract, FieldSlot, FieldWire, OwnerSnapshot, PreparedSlot, TopologyLoan};
use super::{ReferenceError, ReferenceToken};
use crate::resources::edgion_config_data::EdgionConfigDataRef;
use crate::resources::edgion_plugins::ip_acl_refs::IpAclReferenceSet;
use crate::resources::edgion_plugins::ip_reference_set::{IpReadDomain, IpReadScope, IpReferenceSet};
use crate::resources::edgion_plugins::plugin_configs::{GeoIpLocationConfig, GeoRuleKey, GeoRuleSource};
use crate::resources::edgion_plugins::PluginValidation;
use crate::resources::edgion_plugins::{EdgionPlugin, EdgionPlugins, IpRestrictionConfig};
use crate::resources::edgion_stream_plugins::{
    ConnectionIpRestrictionRules, EdgionStreamPlugin, EdgionStreamPlugins, GlobalConnectionIpRestrictionConfig,
    TlsRouteStreamPlugin,
};

#[derive(Clone, PartialEq, Eq)]
enum Site {
    Http(u8, usize),
    Connection(usize),
    Profile(usize, String),
    Tls(usize),
    GeoHttp(u8, usize, bool, usize, usize),
    GeoStream(usize, bool, usize, usize),
}
#[derive(Clone, PartialEq, Eq)]
struct GeoShape {
    supported: bool,
    key: GeoRuleKey,
    source: GeoRuleSource,
    config_invalid: bool,
    group_invalid: bool,
    rule_invalid: bool,
    has_values: bool,
}
struct Root<'a> {
    site: Site,
    shape: Option<GeoShape>,
    acl_state: Option<(bool, bool)>,
    refs: [Option<&'a Vec<EdgionConfigDataRef>>; 2],
}
struct PreparedRoot {
    index: usize,
    site: Site,
    shape: Option<GeoShape>,
    acl_state: Option<(bool, bool)>,
    refs: [Option<Vec<PreparedSlot>>; 2],
}
pub(super) struct IpListSnapshot {
    pub(super) owner: OwnerSnapshot,
    headers: Vec<(u8, usize, bool, String)>,
    roots: Vec<PreparedRoot>,
}
/// Prepared descriptors never own the resource or compiled matchers.
///
/// Loans cannot outlive the actual owner or prepared topology.
/// ```compile_fail
/// use edgion_resources::refs::ip_list_fields::PreparedIpListReferences;
/// let token = {
///     let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
///         "metadata":{"name":"owner"},"spec":{"requestPlugins":[{"type":"IpRestriction","config":{"allowRefs":[{"name":"nets"}]}}]}
///     })).unwrap();
///     let prepared = PreparedIpListReferences::from_plugins(&owner);
///     let binding = prepared.bind_plugins(&owner).unwrap();
///     let entry = binding.http_entry(0).unwrap();
///     let refs = entry.references();
///     let token = refs.allow().next().unwrap();
///     token
/// };
/// let _ = token.validated();
/// ```
pub struct PreparedIpListReferences {
    snapshot: IpListSnapshot,
}
fn wire(reference: &EdgionConfigDataRef) -> FieldWire {
    FieldWire::ConfigData {
        name: reference.name.clone(),
        namespace: reference.namespace.clone(),
    }
}
impl PreparedIpListReferences {
    pub fn from_plugins(owner: &EdgionPlugins) -> Self {
        Self::new(
            OwnerSnapshot::namespaced("edgion.io", "EdgionPlugins", &owner.metadata),
            http_headers(owner),
            http_roots(owner),
        )
    }
    pub fn from_stream_plugins(owner: &EdgionStreamPlugins) -> Self {
        Self::new(
            OwnerSnapshot::namespaced("edgion.io", "EdgionStreamPlugins", &owner.metadata),
            stream_headers(owner),
            stream_roots(owner),
        )
    }
    fn new(owner: OwnerSnapshot, headers: Vec<(u8, usize, bool, String)>, roots: Vec<Root<'_>>) -> Self {
        let roots = roots
            .into_iter()
            .enumerate()
            .map(|(root, value)| {
                let geo = matches!(value.site, Site::GeoHttp(..) | Site::GeoStream(..));
                PreparedRoot {
                    index: root,
                    acl_state: value.acl_state,
                    shape: value.shape,
                    site: value.site.clone(),
                    refs: std::array::from_fn(|side| {
                        value.refs[side].map(|refs| {
                            refs.iter()
                                .enumerate()
                                .map(|(reference, value)| {
                                    PreparedSlot::new(
                                        &owner,
                                        wire(value),
                                        FieldContract::FixedConfigData,
                                        if geo {
                                            FieldSlot::GeoIp { root, reference }
                                        } else {
                                            FieldSlot::IpList {
                                                root,
                                                reference,
                                                deny: side == 1,
                                            }
                                        },
                                    )
                                })
                                .collect()
                        })
                    }),
                }
            })
            .collect();
        Self {
            snapshot: IpListSnapshot { owner, headers, roots },
        }
    }

    fn check(
        &self,
        metadata: &kube::core::ObjectMeta,
        headers: Vec<(u8, usize, bool, String)>,
        roots: &[Root<'_>],
    ) -> Result<(), ReferenceError> {
        if !self.snapshot.owner.matches(metadata)
            || self.snapshot.headers != headers
            || roots.len() != self.snapshot.roots.len()
        {
            return Err(ReferenceError::StaleBinding);
        }
        for (root, prepared) in roots.iter().zip(&self.snapshot.roots) {
            if root.site != prepared.site || root.shape != prepared.shape || root.acl_state != prepared.acl_state {
                return Err(ReferenceError::StaleBinding);
            }
            for (actual, slots) in root.refs.iter().zip(&prepared.refs) {
                let matches = match (actual, slots) {
                    (None, None) => true,
                    (Some(actual), Some(slots)) => {
                        actual.len() == slots.len()
                            && actual.iter().zip(slots).all(|(reference, slot)| {
                                matches!(&slot.wire, FieldWire::ConfigData { name, namespace }
                                    if name == &reference.name && namespace == &reference.namespace)
                            })
                    }
                    _ => false,
                };
                if !matches {
                    return Err(ReferenceError::StaleBinding);
                }
            }
        }
        Ok(())
    }
    pub fn bind_plugins<'a>(&'a self, owner: &'a EdgionPlugins) -> Result<HttpIpListBindings<'a>, ReferenceError> {
        self.check(&owner.metadata, http_headers(owner), &http_roots(owner))?;
        Ok(HttpIpListBindings { prepared: self, owner })
    }
    pub fn bind_stream_plugins<'a>(
        &'a self,
        owner: &'a EdgionStreamPlugins,
    ) -> Result<StreamIpListBindings<'a>, ReferenceError> {
        self.check(&owner.metadata, stream_headers(owner), &stream_roots(owner))?;
        Ok(StreamIpListBindings { prepared: self, owner })
    }
    fn refs<'a>(&'a self, site: &Site, config: &'a IpAclReferenceSet) -> Option<BoundIpListRefs<'a>> {
        let root = self.snapshot.roots.iter().find(|root| &root.site == site)?;
        Some(BoundIpListRefs {
            root,
            config,
            snapshot: &self.snapshot,
        })
    }
}
#[derive(Clone, Copy)]
pub struct BoundIpListRefs<'a> {
    config: &'a IpAclReferenceSet,
    root: &'a PreparedRoot,
    snapshot: &'a IpListSnapshot,
}
impl<'a> BoundIpListRefs<'a> {
    pub fn validate_owner(&self) -> Result<(), ReferenceError> {
        if self.root.refs.iter().flatten().any(|slots| !slots.is_empty()) {
            self.snapshot.owner.source()?;
        }
        Ok(())
    }
    fn side(&self, side: usize) -> impl Iterator<Item = ReferenceToken<'a>> + '_ {
        self.root.refs[side]
            .iter()
            .flatten()
            .map(|slot| slot.token(TopologyLoan::IpList(self.snapshot)))
    }
    pub fn allow(&self) -> impl Iterator<Item = ReferenceToken<'a>> + '_ {
        self.side(0)
    }
    pub fn deny(&self) -> impl Iterator<Item = ReferenceToken<'a>> + '_ {
        self.side(1)
    }
}
pub struct HttpIpListBindings<'a> {
    prepared: &'a PreparedIpListReferences,
    owner: &'a EdgionPlugins,
}
impl<'a> HttpIpListBindings<'a> {
    pub fn http_entry(&self, index: usize) -> Option<HttpIpListEntry<'a>> {
        let EdgionPlugin::IpRestriction(config) = &self.owner.spec.request_plugins.as_ref()?.get(index)?.plugin else {
            return None;
        };
        Some(HttpIpListEntry {
            config,
            refs: self.prepared.refs(&Site::Http(0, index), &config.refs)?,
        })
    }
}
pub struct StreamIpListBindings<'a> {
    prepared: &'a PreparedIpListReferences,
    owner: &'a EdgionStreamPlugins,
}
impl<'a> StreamIpListBindings<'a> {
    pub fn owner(&self) -> &'a EdgionStreamPlugins {
        self.owner
    }
    pub fn connection_entry(&self, index: usize) -> Option<ConnectionIpListEntry<'a>> {
        let EdgionStreamPlugin::IpRestriction(config) = &self.owner.spec.plugins.as_ref()?.get(index)?.plugin else {
            return None;
        };
        Some(ConnectionIpListEntry {
            config,
            refs: self.prepared.refs(&Site::Connection(index), &config.refs)?,
        })
    }
    pub fn tls_entry(&self, index: usize) -> Option<HttpIpListEntry<'a>> {
        let TlsRouteStreamPlugin::IpRestriction(config) =
            &self.owner.spec.tls_route_plugins.as_ref()?.get(index)?.plugin
        else {
            return None;
        };
        Some(HttpIpListEntry {
            config,
            refs: self.prepared.refs(&Site::Tls(index), &config.refs)?,
        })
    }
    pub fn global_entry(&self, index: usize) -> Option<GlobalIpListEntry<'a>> {
        let EdgionStreamPlugin::GlobalConnectionIpRestriction(config) =
            &self.owner.spec.plugins.as_ref()?.get(index)?.plugin
        else {
            return None;
        };
        Some(GlobalIpListEntry {
            owner: self.owner,
            config,
            index,
            prepared: self.prepared,
        })
    }
}
pub struct HttpIpListEntry<'a> {
    config: &'a IpRestrictionConfig,
    refs: BoundIpListRefs<'a>,
}
impl<'a> HttpIpListEntry<'a> {
    pub fn config(&self) -> &'a IpRestrictionConfig {
        self.config
    }
    pub fn references(&self) -> BoundIpListRefs<'a> {
        self.refs
    }
}
pub struct ConnectionIpListEntry<'a> {
    config: &'a ConnectionIpRestrictionRules,
    refs: BoundIpListRefs<'a>,
}
impl<'a> ConnectionIpListEntry<'a> {
    pub fn config(&self) -> &'a ConnectionIpRestrictionRules {
        self.config
    }
    pub fn references(&self) -> BoundIpListRefs<'a> {
        self.refs
    }
}
pub struct GlobalIpListEntry<'a> {
    owner: &'a EdgionStreamPlugins,
    config: &'a GlobalConnectionIpRestrictionConfig,
    index: usize,
    prepared: &'a PreparedIpListReferences,
}
impl<'a> GlobalIpListEntry<'a> {
    pub fn selector(&self) -> Option<ConfigDataField<'a>> {
        StreamConfigDataEntry::from_stream_plugins(self.owner, self.index)?.field()
    }
    pub fn config(&self) -> &'a GlobalConnectionIpRestrictionConfig {
        self.config
    }
    pub fn namespace(&self) -> &str {
        self.prepared.snapshot.owner.namespace().unwrap_or("default")
    }
    pub fn profiles(&self) -> impl Iterator<Item = (&'a str, BoundIpListRefs<'a>)> + '_ {
        self.prepared.snapshot.roots.iter().filter_map(move |root| {
            let Site::Profile(index, name) = &root.site else {
                return None;
            };
            if *index != self.index {
                return None;
            }
            let profile = self.config.profiles.get(name)?;
            Some((
                name.as_str(),
                BoundIpListRefs {
                    root,
                    config: &profile.refs,
                    snapshot: &self.prepared.snapshot,
                },
            ))
        })
    }
}
fn http_entries(owner: &EdgionPlugins) -> impl Iterator<Item = (u8, usize, &EdgionPlugin, bool)> {
    macro_rules! stage {
        ($stage:literal, $field:ident) => {
            owner
                .spec
                .$field
                .iter()
                .flatten()
                .enumerate()
                .map(|(index, entry)| ($stage, index, &entry.plugin, entry.enable))
        };
    }
    stage!(0, request_plugins)
        .chain(stage!(1, upstream_response_filter_plugins))
        .chain(stage!(2, upstream_response_body_filter_plugins))
        .chain(stage!(3, upstream_response_plugins))
}
fn http_headers(owner: &EdgionPlugins) -> Vec<(u8, usize, bool, String)> {
    let stages = [
        owner.spec.request_plugins.as_ref().map(Vec::len),
        owner.spec.upstream_response_filter_plugins.as_ref().map(Vec::len),
        owner.spec.upstream_response_body_filter_plugins.as_ref().map(Vec::len),
        owner.spec.upstream_response_plugins.as_ref().map(Vec::len),
    ];
    let mut headers: Vec<_> = stages
        .into_iter()
        .enumerate()
        .map(|(stage, len)| (stage as u8, len.unwrap_or_default(), len.is_some(), String::new()))
        .collect();
    headers.extend(
        http_entries(owner).map(|(stage, index, plugin, enabled)| (stage, index, enabled, plugin.type_name().into())),
    );
    headers
}
fn stream_headers(owner: &EdgionStreamPlugins) -> Vec<(u8, usize, bool, String)> {
    let mut headers = vec![
        (
            0,
            owner.spec.plugins.as_ref().map_or(0, Vec::len),
            owner.spec.plugins.is_some(),
            String::new(),
        ),
        (
            1,
            owner.spec.tls_route_plugins.as_ref().map_or(0, Vec::len),
            owner.spec.tls_route_plugins.is_some(),
            String::new(),
        ),
    ];
    headers.extend(
        owner
            .spec
            .plugins
            .iter()
            .flatten()
            .enumerate()
            .map(|(index, entry)| (0, index, entry.enable, entry.type_name().into())),
    );
    headers.extend(
        owner
            .spec
            .tls_route_plugins
            .iter()
            .flatten()
            .enumerate()
            .map(|(index, entry)| (1, index, entry.enable, entry.type_name().into())),
    );
    headers
}
fn http_roots(owner: &EdgionPlugins) -> Vec<Root<'_>> {
    let mut roots = Vec::new();
    for (stage, index, plugin, enabled) in http_entries(owner) {
        if let EdgionPlugin::IpRestriction(config) = plugin {
            roots.push(Root {
                shape: None,
                acl_state: Some((config.validation_error().is_some(), enabled && stage == 0)),
                site: Site::Http(stage, index),
                refs: [config.refs.allow_refs.as_ref(), config.refs.deny_refs.as_ref()],
            });
        }
    }
    for (stage, index, plugin, enabled) in http_entries(owner) {
        if let EdgionPlugin::GeoIpLocation(config) = plugin {
            let supported = stage == 0 && enabled && config.check_fields(false).is_none();
            add_geo_roots(&mut roots, config, supported, |deny, group, rule| {
                Site::GeoHttp(stage, index, deny, group, rule)
            });
        }
    }
    roots
}
fn stream_roots(owner: &EdgionStreamPlugins) -> Vec<Root<'_>> {
    let mut roots = Vec::new();
    for (index, entry) in owner.spec.plugins.iter().flatten().enumerate() {
        match &entry.plugin {
            EdgionStreamPlugin::IpRestriction(config) => roots.push(Root {
                shape: None,
                site: Site::Connection(index),
                acl_state: Some((config.validation_error().is_some(), entry.enable)),
                refs: [config.refs.allow_refs.as_ref(), config.refs.deny_refs.as_ref()],
            }),
            EdgionStreamPlugin::GlobalConnectionIpRestriction(config) => {
                let acl_state = (config.validation_error().is_some(), entry.enable && config.enable);
                let mut names: Vec<_> = config.profiles.keys().collect();
                names.sort();
                for name in names {
                    let profile = &config.profiles[name];
                    roots.push(Root {
                        shape: None,
                        site: Site::Profile(index, name.clone()),
                        acl_state: Some(acl_state),
                        refs: [profile.refs.allow_refs.as_ref(), profile.refs.deny_refs.as_ref()],
                    });
                }
            }
            EdgionStreamPlugin::GeoIpLocation(config) => add_geo_roots(
                &mut roots,
                config,
                entry.enable && config.check_fields(true).is_none(),
                |deny, group, rule| Site::GeoStream(index, deny, group, rule),
            ),
            _ => {}
        }
    }
    for (index, entry) in owner.spec.tls_route_plugins.iter().flatten().enumerate() {
        if let TlsRouteStreamPlugin::IpRestriction(config) = &entry.plugin {
            roots.push(Root {
                shape: None,
                site: Site::Tls(index),
                acl_state: Some((config.validation_error().is_some(), entry.enable)),
                refs: [config.refs.allow_refs.as_ref(), config.refs.deny_refs.as_ref()],
            });
        }
    }
    roots
}
fn add_geo_roots<'a>(
    roots: &mut Vec<Root<'a>>,
    config: &'a GeoIpLocationConfig,
    supported: bool,
    site: impl Fn(bool, usize, usize) -> Site,
) {
    for (deny, groups) in [(true, &config.deny_rule_groups), (false, &config.allow_rule_groups)] {
        for (group, value) in groups.iter().enumerate() {
            for (rule, value_rule) in value.rules.iter().enumerate() {
                roots.push(Root {
                    site: site(deny, group, rule),
                    acl_state: None,
                    shape: Some(GeoShape {
                        supported: supported && value_rule.key == GeoRuleKey::Cidr,
                        key: value_rule.key,
                        source: value_rule.source,
                        config_invalid: config.invalid_input,
                        group_invalid: value.invalid_input,
                        rule_invalid: value_rule.cidr.invalid_input,
                        has_values: !value_rule.values.is_empty(),
                    }),
                    refs: [Some(&value_rule.cidr.ip_refs), None],
                });
            }
        }
    }
}

fn geo_rule(
    config: &GeoIpLocationConfig,
    deny: bool,
    group: usize,
    rule: usize,
) -> Option<&crate::resources::edgion_plugins::plugin_configs::GeoRule> {
    (if deny {
        &config.deny_rule_groups
    } else {
        &config.allow_rule_groups
    })
    .get(group)?
    .rules
    .get(rule)
}
fn geo_rule_mut(
    config: &mut GeoIpLocationConfig,
    deny: bool,
    group: usize,
    rule: usize,
) -> Option<&mut crate::resources::edgion_plugins::plugin_configs::GeoRule> {
    (if deny {
        &mut config.deny_rule_groups
    } else {
        &mut config.allow_rule_groups
    })
    .get_mut(group)?
    .rules
    .get_mut(rule)
}
fn http_geo(owner: &EdgionPlugins, stage: u8, index: usize) -> Option<&GeoIpLocationConfig> {
    let plugin = match stage {
        0 => &owner.spec.request_plugins.as_ref()?.get(index)?.plugin,
        1 => &owner.spec.upstream_response_filter_plugins.as_ref()?.get(index)?.plugin,
        2 => {
            &owner
                .spec
                .upstream_response_body_filter_plugins
                .as_ref()?
                .get(index)?
                .plugin
        }
        3 => &owner.spec.upstream_response_plugins.as_ref()?.get(index)?.plugin,
        _ => return None,
    };
    let EdgionPlugin::GeoIpLocation(config) = plugin else {
        return None;
    };
    Some(config)
}
fn http_plugin_mut(owner: &mut EdgionPlugins, stage: u8, index: usize) -> Option<&mut EdgionPlugin> {
    Some(match stage {
        0 => &mut owner.spec.request_plugins.as_mut()?.get_mut(index)?.plugin,
        1 => {
            &mut owner
                .spec
                .upstream_response_filter_plugins
                .as_mut()?
                .get_mut(index)?
                .plugin
        }
        2 => {
            &mut owner
                .spec
                .upstream_response_body_filter_plugins
                .as_mut()?
                .get_mut(index)?
                .plugin
        }
        3 => &mut owner.spec.upstream_response_plugins.as_mut()?.get_mut(index)?.plugin,
        _ => return None,
    })
}
pub struct BoundGeoIpAccess<'a> {
    config: &'a IpReferenceSet,
    root: &'a PreparedRoot,
    snapshot: &'a IpListSnapshot,
    coordinates: (bool, usize, usize),
}
/// Mutable loans expose resolution metadata while preserving authored rules.
/// ```compile_fail
/// use edgion_resources::refs::ip_list_fields::BoundGeoIpAccessMut;
/// fn rewrite_rule(mut leaf: BoundGeoIpAccessMut<'_>) {
///     leaf.config().ip_refs.clear();
/// }
/// ```
pub struct BoundGeoIpAccessMut<'a> {
    config: &'a mut IpReferenceSet,
    root: &'a PreparedRoot,
    snapshot: &'a IpListSnapshot,
    coordinates: (bool, usize, usize),
}
macro_rules! geo_access {
    () => {
        pub fn config(&self) -> &IpReferenceSet {
            self.config
        }
        pub fn coordinates(&self) -> (bool, usize, usize) {
            self.coordinates
        }
        pub fn is_supported(&self) -> bool {
            self.root.shape.as_ref().is_some_and(|shape| shape.supported)
        }
        pub fn validate_owner(&self) -> Result<(), ReferenceError> {
            self.snapshot.owner.source()?;
            if self
                .root
                .shape
                .as_ref()
                .is_none_or(|shape| shape.rule_invalid != self.config.invalid_input)
            {
                return Err(ReferenceError::StaleBinding);
            }
            let slots = self.root.refs[0].as_ref().ok_or(ReferenceError::StaleBinding)?;
            if self.config.ip_refs.len() != slots.len()
                || !self
                    .config
                    .ip_refs
                    .iter()
                    .zip(slots)
                    .all(|(value, slot)| wire(value) == slot.wire)
            {
                return Err(ReferenceError::StaleBinding);
            }
            Ok(())
        }
        pub fn references(&self) -> Result<impl Iterator<Item = ReferenceToken<'_>>, ReferenceError> {
            self.validate_owner()?;
            Ok(self.root.refs[0]
                .iter()
                .flatten()
                .map(|slot| slot.token(TopologyLoan::IpList(self.snapshot))))
        }
        fn resolution(
            &self,
            scopes: &[IpReadScope],
        ) -> Result<crate::resources::edgion_plugins::ip_reference_set::IpReadResolution, ReferenceError> {
            super::owned::ip_read_resolution(
                &self.snapshot.owner,
                IpReadDomain::IpList,
                self.root.index,
                None,
                self.references()?,
                scopes,
            )
        }
        pub fn read_scopes(&self) -> Result<Option<Vec<IpReadScope>>, ReferenceError> {
            let Some(proof) = self.config.resolved_refs.as_deref() else {
                return Ok(None);
            };
            let scopes: Vec<_> = proof.slots.iter().map(|slot| slot.scope).collect();
            if self.resolution(&scopes)? != *proof {
                return Err(ReferenceError::StaleBinding);
            }
            Ok(Some(scopes))
        }
    };
}
impl BoundGeoIpAccess<'_> {
    geo_access!();
}
impl BoundGeoIpAccessMut<'_> {
    geo_access!();
    pub fn set_read_scopes(&mut self, scopes: &[IpReadScope]) -> Result<(), ReferenceError> {
        if !self.is_supported() {
            return Err(ReferenceError::UnsupportedTarget);
        }
        let proof = self.resolution(scopes)?;
        self.config.resolved_refs = Some(Box::new(proof));
        Ok(())
    }
}
pub struct BoundGeoIpEntry<'a> {
    config: &'a GeoIpLocationConfig,
    leaves: Vec<BoundGeoIpAccess<'a>>,
}
impl<'a> BoundGeoIpEntry<'a> {
    pub fn config(&self) -> &'a GeoIpLocationConfig {
        self.config
    }
    pub fn leaves(&self) -> impl Iterator<Item = &BoundGeoIpAccess<'a>> {
        self.leaves.iter()
    }
}
impl PreparedIpListReferences {
    pub fn visit_geo_plugins(
        &self,
        owner: &EdgionPlugins,
        mut visit: impl for<'a> FnMut(BoundGeoIpAccess<'a>),
    ) -> Result<(), ReferenceError> {
        self.check(&owner.metadata, http_headers(owner), &http_roots(owner))?;
        for root in &self.snapshot.roots {
            let Site::GeoHttp(stage, index, deny, group, rule) = root.site else {
                continue;
            };
            let config = http_geo(owner, stage, index).ok_or(ReferenceError::StaleBinding)?;
            let value = geo_rule(config, deny, group, rule).ok_or(ReferenceError::StaleBinding)?;
            visit(BoundGeoIpAccess {
                config: &value.cidr,
                root,
                snapshot: &self.snapshot,
                coordinates: (deny, group, rule),
            });
        }
        Ok(())
    }
    pub fn visit_geo_stream_plugins(
        &self,
        owner: &EdgionStreamPlugins,
        mut visit: impl for<'a> FnMut(BoundGeoIpAccess<'a>),
    ) -> Result<(), ReferenceError> {
        self.check(&owner.metadata, stream_headers(owner), &stream_roots(owner))?;
        for root in &self.snapshot.roots {
            let Site::GeoStream(index, deny, group, rule) = root.site else {
                continue;
            };
            let entry = &owner.spec.plugins.as_ref().ok_or(ReferenceError::StaleBinding)?[index];
            let EdgionStreamPlugin::GeoIpLocation(config) = &entry.plugin else {
                return Err(ReferenceError::StaleBinding);
            };
            let value = geo_rule(config, deny, group, rule).ok_or(ReferenceError::StaleBinding)?;
            visit(BoundGeoIpAccess {
                config: &value.cidr,
                root,
                snapshot: &self.snapshot,
                coordinates: (deny, group, rule),
            });
        }
        Ok(())
    }
}
impl<'a> HttpIpListBindings<'a> {
    pub fn geo_entry(&self, index: usize) -> Option<BoundGeoIpEntry<'a>> {
        let config = http_geo(self.owner, 0, index)?;
        let mut leaves = Vec::new();
        for root in &self.prepared.snapshot.roots {
            let Site::GeoHttp(0, current, deny, group, rule) = root.site else {
                continue;
            };
            if current != index {
                continue;
            }
            let value = geo_rule(config, deny, group, rule)?;
            leaves.push(BoundGeoIpAccess {
                config: &value.cidr,
                root,
                snapshot: &self.prepared.snapshot,
                coordinates: (deny, group, rule),
            });
        }
        Some(BoundGeoIpEntry { config, leaves })
    }
}
impl<'a> StreamIpListBindings<'a> {
    pub fn geo_entry(&self, index: usize) -> Option<BoundGeoIpEntry<'a>> {
        let entry = self.owner.spec.plugins.as_ref()?.get(index)?;
        let EdgionStreamPlugin::GeoIpLocation(config) = &entry.plugin else {
            return None;
        };
        let mut leaves = Vec::new();
        for root in &self.prepared.snapshot.roots {
            let Site::GeoStream(current, deny, group, rule) = root.site else {
                continue;
            };
            if current != index {
                continue;
            }
            let value = geo_rule(config, deny, group, rule)?;
            leaves.push(BoundGeoIpAccess {
                config: &value.cidr,
                root,
                snapshot: &self.prepared.snapshot,
                coordinates: (deny, group, rule),
            });
        }
        Some(BoundGeoIpEntry { config, leaves })
    }
}
#[cfg(test)]
#[path = "../../../tests/unit/resources/refs/ip_list_fields_test.rs"]
mod tests;

/// Side identity is part of the owning proof; allow and deny are not interchangeable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpListSide {
    Allow,
    Deny,
}
impl IpListSide {
    fn index(self) -> usize {
        match self {
            Self::Allow => 0,
            Self::Deny => 1,
        }
    }
}
impl<'a> BoundIpListRefs<'a> {
    pub fn config(&self) -> &'a IpAclReferenceSet {
        self.config
    }
    pub fn is_supported(&self) -> bool {
        self.root
            .acl_state
            .is_some_and(|(invalid, enabled)| !invalid && enabled)
    }
    pub fn references(&self, side: IpListSide) -> impl Iterator<Item = ReferenceToken<'a>> + '_ {
        self.side(side.index())
    }
    fn resolution(
        &self,
        side: IpListSide,
        scopes: &[IpReadScope],
    ) -> Result<crate::resources::edgion_plugins::ip_reference_set::IpReadResolution, ReferenceError> {
        self.validate_owner()?;
        super::owned::ip_read_resolution(
            &self.snapshot.owner,
            IpReadDomain::IpList,
            self.root.index,
            Some((side.index(), None)),
            self.references(side),
            scopes,
        )
    }
    pub fn read_scopes(&self, side: IpListSide) -> Result<Option<Vec<IpReadScope>>, ReferenceError> {
        self.validate_owner()?;
        let stored = match side {
            IpListSide::Allow => self.config.resolved_allow_refs.as_deref(),
            IpListSide::Deny => self.config.resolved_deny_refs.as_deref(),
        };
        let Some(stored) = stored else {
            return Ok(None);
        };
        let scopes: Vec<_> = stored.slots.iter().map(|slot| slot.scope).collect();
        if *stored != self.resolution(side, &scopes)? {
            return Err(ReferenceError::StaleBinding);
        }
        Ok(Some(scopes))
    }
}
pub struct BoundIpListRefsMut<'a> {
    config: &'a mut IpAclReferenceSet,
    root: &'a PreparedRoot,
    snapshot: &'a IpListSnapshot,
}
impl BoundIpListRefsMut<'_> {
    fn borrowed(&self) -> BoundIpListRefs<'_> {
        BoundIpListRefs {
            config: self.config,
            root: self.root,
            snapshot: self.snapshot,
        }
    }
    pub fn is_supported(&self) -> bool {
        self.borrowed().is_supported()
    }
    pub fn references(&self, side: IpListSide) -> impl Iterator<Item = ReferenceToken<'_>> {
        self.root.refs[side.index()]
            .iter()
            .flatten()
            .map(|slot| slot.token(TopologyLoan::IpList(self.snapshot)))
    }
    pub fn set_read_scopes(&mut self, side: IpListSide, scopes: &[IpReadScope]) -> Result<(), ReferenceError> {
        let proof = self.borrowed().resolution(side, scopes)?;
        let target = match side {
            IpListSide::Allow => &mut self.config.resolved_allow_refs,
            IpListSide::Deny => &mut self.config.resolved_deny_refs,
        };
        *target = Some(Box::new(proof));
        Ok(())
    }
}
fn stream_acl_mut<'a>(owner: &'a mut EdgionStreamPlugins, site: &Site) -> Option<&'a mut IpAclReferenceSet> {
    match site {
        Site::Connection(index) => {
            let EdgionStreamPlugin::IpRestriction(config) = &mut owner.spec.plugins.as_mut()?.get_mut(*index)?.plugin
            else {
                return None;
            };
            Some(&mut config.refs)
        }
        Site::Profile(index, name) => {
            let EdgionStreamPlugin::GlobalConnectionIpRestriction(config) =
                &mut owner.spec.plugins.as_mut()?.get_mut(*index)?.plugin
            else {
                return None;
            };
            Some(&mut config.profiles.get_mut(name)?.refs)
        }
        Site::Tls(index) => {
            let TlsRouteStreamPlugin::IpRestriction(config) =
                &mut owner.spec.tls_route_plugins.as_mut()?.get_mut(*index)?.plugin
            else {
                return None;
            };
            Some(&mut config.refs)
        }
        _ => None,
    }
}
pub enum BoundIpListFieldMut<'a> {
    Acl(BoundIpListRefsMut<'a>),
    Geo(BoundGeoIpAccessMut<'a>),
}

impl PreparedIpListReferences {
    fn geo_field_mut<'a>(
        &'a self,
        root: &'a PreparedRoot,
        config: &'a mut GeoIpLocationConfig,
        deny: bool,
        group: usize,
        rule: usize,
    ) -> Result<BoundIpListFieldMut<'a>, ReferenceError> {
        let value = geo_rule_mut(config, deny, group, rule).ok_or(ReferenceError::StaleBinding)?;
        value.cidr.clear_read_metadata();
        Ok(BoundIpListFieldMut::Geo(BoundGeoIpAccessMut {
            config: &mut value.cidr,
            root,
            snapshot: &self.snapshot,
            coordinates: (deny, group, rule),
        }))
    }

    /// Clear imported IP metadata, then lend each field to the resolver.
    pub fn visit_plugins_mut(
        &self,
        owner: &mut EdgionPlugins,
        mut visit: impl for<'a> FnMut(BoundIpListFieldMut<'a>),
    ) -> Result<(), ReferenceError> {
        self.check(&owner.metadata, http_headers(owner), &http_roots(owner))?;
        for root in &self.snapshot.roots {
            let field = match root.site {
                Site::Http(stage, index) => {
                    let Some(EdgionPlugin::IpRestriction(config)) = http_plugin_mut(owner, stage, index) else {
                        return Err(ReferenceError::StaleBinding);
                    };
                    config.refs.clear_read_metadata();
                    if stage != 0 {
                        continue;
                    }
                    BoundIpListFieldMut::Acl(BoundIpListRefsMut {
                        config: &mut config.refs,
                        root,
                        snapshot: &self.snapshot,
                    })
                }
                Site::GeoHttp(stage, index, deny, group, rule) => {
                    let Some(EdgionPlugin::GeoIpLocation(config)) = http_plugin_mut(owner, stage, index) else {
                        return Err(ReferenceError::StaleBinding);
                    };
                    self.geo_field_mut(root, config, deny, group, rule)?
                }
                _ => return Err(ReferenceError::StaleBinding),
            };
            visit(field);
        }
        Ok(())
    }

    /// Clear imported IP metadata, then lend each field to the resolver.
    pub fn visit_stream_plugins_mut(
        &self,
        owner: &mut EdgionStreamPlugins,
        mut visit: impl for<'a> FnMut(BoundIpListFieldMut<'a>),
    ) -> Result<(), ReferenceError> {
        self.check(&owner.metadata, stream_headers(owner), &stream_roots(owner))?;
        for root in &self.snapshot.roots {
            let field = match root.site {
                Site::GeoStream(index, deny, group, rule) => {
                    let entry = owner
                        .spec
                        .plugins
                        .as_mut()
                        .and_then(|entries| entries.get_mut(index))
                        .ok_or(ReferenceError::StaleBinding)?;
                    let EdgionStreamPlugin::GeoIpLocation(config) = &mut entry.plugin else {
                        return Err(ReferenceError::StaleBinding);
                    };
                    self.geo_field_mut(root, config, deny, group, rule)?
                }
                _ => {
                    let config = stream_acl_mut(owner, &root.site).ok_or(ReferenceError::StaleBinding)?;
                    config.clear_read_metadata();
                    BoundIpListFieldMut::Acl(BoundIpListRefsMut {
                        config,
                        root,
                        snapshot: &self.snapshot,
                    })
                }
            };
            visit(field);
        }
        Ok(())
    }
}
