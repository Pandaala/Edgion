//! Bind live IpList references to read authority independently of target state.
use crate::conf_mgr::sync_runtime::resource_processor::ref_grant::read_after_registering_cross_ns_dependency;
use crate::conf_mgr::sync_runtime::resource_processor::{HandlerContext, ResourceRef};
use crate::config::is_reference_grant_validation_enabled;
use edgion_resources::refs::condition_fields::BoundIpAccessMut;
use edgion_resources::refs::ip_list_fields::{
    BoundGeoIpAccessMut, BoundIpListFieldMut, BoundIpListRefsMut, IpListSide, PreparedIpListReferences,
};
use edgion_resources::refs::{BoundFieldReference, ReferenceError, ReferenceToken, ResourceScope};
use edgion_resources::resources::edgion_plugins::ip_reference_set::IpReadScope;
use edgion_resources::{EdgionPlugins, EdgionStreamPlugins};

pub(super) fn validated_ip_reference<'a>(
    token: &'a ReferenceToken<'_>,
) -> Result<BoundFieldReference<'a>, ReferenceError> {
    let bound = token.validated()?;
    let source = bound.source().group_kind();
    let target = bound.target().group_kind();
    if source.group() != "edgion.io"
        || !matches!(
            source.kind(),
            "EdgionPlugins" | "EdgionStreamPlugins" | "EdgionGatewayConfig"
        )
        || (source.kind() == "EdgionGatewayConfig"
            && bound.source().scope() != edgion_resources::refs::ResourceScope::Cluster)
        || target.group() != "edgion.io"
        || target.kind() != "EdgionConfigData"
    {
        return Err(ReferenceError::UnsupportedTarget);
    }
    Ok(bound)
}

fn read_scope(token: ReferenceToken<'_>, owner: &ResourceRef, ctx: &HandlerContext, validation: bool) -> IpReadScope {
    let bound = match validated_ip_reference(&token) {
        Ok(bound) => bound,
        Err(error) => {
            ctx.record_ip_binding_error(error);
            return IpReadScope::Denied;
        }
    };
    if bound.is_same_namespace() {
        return IpReadScope::SameNamespace;
    }
    if bound.source().scope() == ResourceScope::Cluster {
        return if validation {
            IpReadScope::ClusterOnly
        } else {
            IpReadScope::ValidationDisabled
        };
    }
    let Some(namespace) = bound.target().scope().namespace() else {
        return IpReadScope::Denied;
    };
    read_after_registering_cross_ns_dependency(ctx.runtime(), namespace, owner, || {
        if !validation {
            IpReadScope::ValidationDisabled
        } else if ctx.runtime().ref_grant_store.check_query(bound.grant_query()) {
            IpReadScope::GrantAuthorized
        } else {
            IpReadScope::ClusterOnly
        }
    })
}

fn read_scopes<'a>(
    tokens: impl Iterator<Item = ReferenceToken<'a>>,
    owner: &ResourceRef,
    ctx: &HandlerContext,
) -> Vec<IpReadScope> {
    let validation = is_reference_grant_validation_enabled();
    tokens.map(|token| read_scope(token, owner, ctx, validation)).collect()
}

pub(super) fn bind_condition(mut leaf: BoundIpAccessMut<'_>, owner: &ResourceRef, ctx: &HandlerContext) {
    if leaf.is_supported() {
        let result = leaf.references().map(|tokens| read_scopes(tokens, owner, ctx));
        if let Err(error) = result.and_then(|scopes| leaf.set_read_scopes(&scopes)) {
            ctx.record_ip_binding_error(error);
        }
    }
}

fn bind_acl(mut leaf: BoundIpListRefsMut<'_>, owner: &ResourceRef, ctx: &HandlerContext) -> Result<(), ReferenceError> {
    for side in [IpListSide::Allow, IpListSide::Deny] {
        if !leaf.is_supported() {
            // Inactive ACL slots can report authored syntax errors without acquiring authority.
            for token in leaf.references(side) {
                if let Err(error) = validated_ip_reference(&token) {
                    ctx.record_ip_binding_error(error);
                }
            }
            continue;
        }
        let scopes = read_scopes(leaf.references(side), owner, ctx);
        if !scopes.is_empty() {
            leaf.set_read_scopes(side, &scopes)?;
        }
    }
    Ok(())
}

fn bind_geo(
    mut leaf: BoundGeoIpAccessMut<'_>,
    owner: &ResourceRef,
    ctx: &HandlerContext,
) -> Result<(), ReferenceError> {
    if leaf.is_supported() {
        let scopes = read_scopes(leaf.references()?, owner, ctx);
        leaf.set_read_scopes(&scopes)?;
    }
    Ok(())
}

fn bind_field(field: BoundIpListFieldMut<'_>, owner: &ResourceRef, ctx: &HandlerContext) {
    let result = match field {
        BoundIpListFieldMut::Geo(leaf) => bind_geo(leaf, owner, ctx),
        BoundIpListFieldMut::Acl(leaf) => bind_acl(leaf, owner, ctx),
    };
    if let Err(error) = result {
        ctx.record_ip_binding_error(error);
    }
}

pub(super) fn bind_http(ep: &mut EdgionPlugins, owner: &ResourceRef, ctx: &HandlerContext) {
    let prepared = PreparedIpListReferences::from_plugins(ep);
    if let Err(error) = prepared.visit_plugins_mut(ep, |field| bind_field(field, owner, ctx)) {
        ctx.record_ip_binding_error(error);
    }
}

pub(super) fn bind_stream(esp: &mut EdgionStreamPlugins, owner: &ResourceRef, ctx: &HandlerContext) {
    let prepared = PreparedIpListReferences::from_stream_plugins(esp);
    if let Err(error) = prepared.visit_stream_plugins_mut(esp, |field| bind_field(field, owner, ctx)) {
        ctx.record_ip_binding_error(error);
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/ip_list_refs_test.rs"]
mod tests;
