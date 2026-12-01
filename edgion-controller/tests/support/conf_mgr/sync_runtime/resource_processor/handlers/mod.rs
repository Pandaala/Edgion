use super::*;

#[cfg(test)]
pub(super) fn resolve_policy_ancestor_gateways(
    policy_ns: &str,
    target_service_names: &[&str],
    policy_key: &str,
    ctx: &HandlerContext,
) -> BTreeMap<String, BTreeSet<String>> {
    let targets: Vec<PolicyTargetKey> = target_service_names
        .iter()
        .map(|name| PolicyTargetKey {
            target_kind: PolicyTargetKind::Service,
            namespace: policy_ns.to_string(),
            name: (*name).to_string(),
        })
        .collect();
    resolve_policy_ancestor_gateways_for_targets(&targets, policy_key, ctx)
        .into_iter()
        .map(|(gateway, targets)| {
            let service_keys = targets
                .into_iter()
                .map(|target| format!("{}/{}", target.namespace, target.name))
                .collect();
            (gateway, service_keys)
        })
        .collect()
}

/// Register a matching listener for tests that exercise accepted Route conditions.
pub(super) fn register_route_parent_gateway(ctx: &HandlerContext, namespace: &str, name: &str) {
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::Gateway;
    use std::sync::Arc;

    let processor = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        ctx.runtime_arc().clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    let gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"namespace": namespace, "name": name},
        "spec": {"gatewayClassName": "edgion", "listeners": [{"name": "http", "protocol": "HTTP", "port": 80}]}
    }))
    .unwrap();
    raw.upsert(format!("{namespace}/{name}"), Arc::new(gateway));
    processor.set_raw_store(raw);
    ctx.runtime().processor_registry.register(processor);
}
