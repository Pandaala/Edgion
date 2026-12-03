use super::*;
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::ResourceKind;
use serde_json::json;
use std::sync::Arc;

#[test]
fn read_scope_validates_each_slot_before_grant_authority() {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    let owner_ref = ResourceRef::new(ResourceKind::EdgionPlugins, None, "owner".into());
    let owner: EdgionPlugins = serde_json::from_value(json!({"metadata":{"name":"owner"},"spec":{"requestPlugins":[{
        "type":"IpRestriction","config":{"allowRefs":[{"name":"same"},{"name":"cross","namespace":"ops"},{"name":"bad/name","namespace":"invalid"}]}
    }]}})).unwrap();
    let prepared = PreparedIpListReferences::from_plugins(&owner);
    let binding = prepared.bind_plugins(&owner).unwrap();
    let entry = binding.http_entry(0).unwrap();
    let grant = serde_json::from_value(json!({"metadata":{"name":"grant","namespace":"ops"},"spec":{
        "from":[{"group":"edgion.io","kind":"EdgionPlugins","namespace":"default"}],
        "to":[{"group":"edgion.io","kind":"EdgionConfigData","name":"cross"}]}}))
    .unwrap();
    runtime.ref_grant_store.upsert("ops/grant".into(), Arc::new(grant));
    for (enabled, expected_cross) in [
        (false, IpReadScope::ValidationDisabled),
        (true, IpReadScope::GrantAuthorized),
    ] {
        let refs = entry.references();
        let scopes: Vec<_> = refs
            .allow()
            .map(|token| read_scope(token, &owner_ref, &ctx, enabled))
            .collect();
        assert_eq!(
            scopes,
            [IpReadScope::SameNamespace, expected_cross, IpReadScope::Denied]
        );
        assert!(runtime.cross_ns_ref_mgr.get_refs("ops").contains(&owner_ref));
        assert!(runtime.cross_ns_ref_mgr.get_refs("invalid").is_empty());
    }
}

#[test]
fn other_reference_roles_cannot_mint_an_ip_binding() {
    use edgion_resources::refs::plugin_fields::PreparedPluginReferences;
    let owner: EdgionPlugins = serde_json::from_value(json!({"metadata":{"name":"owner"},"spec":{"requestPlugins":[
        {"type":"Csrf","config":{"secretRef":{"name":"nets"}}}
    ]}}))
    .unwrap();
    let prepared = PreparedPluginReferences::from_plugins(&owner);
    let binding = prepared.bind(&owner).unwrap();
    let entry = binding.request_entries().next().unwrap();
    let refs = entry.references().unwrap();
    assert!(validated_ip_reference(&refs.csrf_secret().unwrap()).is_err());
}
