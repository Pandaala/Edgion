//! Grant decisions for fixed Redis and Webhook references. The Gateway owns live provider availability.

use crate::conf_mgr::sync_runtime::resource_processor::ref_grant::read_after_registering_cross_ns_dependency;
use crate::conf_mgr::sync_runtime::resource_processor::{HandlerContext, ResolvedRefsError, ResourceRef};
use edgion_resources::refs::link_sys_grants::LinkSysConsumer;
use edgion_resources::ResourceMeta;

/// Rebuild after the handler clears its shared cross-namespace dependencies.
/// As with CredentialInjector, using a foreign connector always requires a Grant.
pub(super) fn bind(consumer: &mut impl LinkSysConsumer, owner: &ResourceRef, ctx: &HandlerContext) {
    let runtime = ctx.runtime();
    consumer.bind_link_sys_grants(|query| {
        let Some(namespace) = query.target().scope().namespace() else {
            return false;
        };
        read_after_registering_cross_ns_dependency(runtime, namespace, owner, || {
            runtime.ref_grant_store.check_query(query)
        })
    });
}

/// Report the same decision that is published, without a second authorization read.
pub(super) fn status_error<T: LinkSysConsumer + ResourceMeta + kube::Resource>(
    consumer: &T,
) -> Option<ResolvedRefsError> {
    let (namespace, name) = consumer.denied_link_sys()?;
    Some(ResolvedRefsError::RefNotPermitted {
        from_namespace: consumer.meta().namespace.as_deref().unwrap_or("default").to_owned(),
        from_kind: T::kind_name(),
        target_namespace: namespace.to_owned(),
        target_name: name.to_owned(),
    })
}

#[cfg(test)]
#[path = "../../../../../tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/link_sys_refs_test.rs"]
mod tests;
