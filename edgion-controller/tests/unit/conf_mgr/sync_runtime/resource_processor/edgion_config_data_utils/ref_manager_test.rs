use super::*;
use edgion_resources::ResourceKind;

#[test]
fn owner_retargeting_retires_empty_buckets_and_preserves_shared_dependents() {
    let manager = EdgionConfigDataRefManager::new();
    let owner = ResourceRef::new(ResourceKind::EdgionPlugins, Some("default".into()), "policy".into());
    let sibling = ResourceRef::new(ResourceKind::Gateway, Some("default".into()), "policy".into());
    manager.add_ref("default/shared".into(), owner.clone());
    manager.add_ref("default/shared".into(), sibling.clone());
    for index in 0..128 {
        manager.clear_refs_from(&owner);
        let target = format!("default/missing-{index}");
        manager.add_ref(target.clone(), owner.clone());
        manager.add_ref(target.clone(), owner.clone());
        let entries = manager.refs.read();
        assert_eq!(entries.len(), 2, "historical empty buckets must be removed");
        assert_eq!(entries[&target].len(), 1, "duplicate add stays idempotent");
        assert_eq!(entries["default/shared"], HashSet::from([sibling.clone()]));
        if index > 0 {
            assert!(!entries.contains_key(&format!("default/missing-{}", index - 1)));
        }
    }
    manager.clear_refs_from(&owner);
    manager.clear_refs_from(&owner);
    assert_eq!(manager.refs.read().len(), 1);
    assert_eq!(manager.get_refs("default/shared"), std::slice::from_ref(&sibling));
    manager.clear_refs_from(&sibling);
    assert!(manager.refs.read().is_empty());
    let bare = ResourceRef::new(ResourceKind::EdgionPlugins, None, "policy".into());
    manager.add_ref("default/new".into(), owner.clone());
    manager.add_ref("default/new".into(), bare.clone());
    manager.clear_refs_from(&owner);
    assert_eq!(manager.get_refs("default/new"), [bare]);
    manager.clear_all();
    assert!(manager.refs.read().is_empty());
}
