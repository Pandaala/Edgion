use super::*;
use serde_json::json;

#[test]
fn cleanup_evidence_is_test_only_and_recomputed_from_source() {
    for name in [CA_SECRET, LEAF_SECRET] {
        let source = json!({
            "metadata":{"name": name, "labels":{(managed_by::KEY):"conf-sync-ca"}},
            "data":{"ca.crt":"YWJj","ca.key":"ZGVm"},
            "confSyncManagedNonempty":true
        });
        assert!(project_secret(source.clone(), false)
            .get("confSyncManagedNonempty")
            .is_none());
        let view = project_secret(source.clone(), true);
        assert_eq!(view["confSyncManagedNonempty"], true);
        assert!(view.pointer("/metadata/labels").is_none());
        assert_eq!(view["data"]["ca.crt"], MASK);
        for (path, replacement) in [
            ("/metadata/name", json!("other")),
            ("/metadata/labels", json!({})),
            ("/metadata/labels", json!({(managed_by::KEY):"other"})),
            ("/data", json!({})),
            ("/data/ca.key", json!("")),
            ("/data/ca.key", json!(null)),
            ("/data/ca.key", json!(MASK)),
        ] {
            let mut invalid = source.clone();
            *invalid.pointer_mut(path).unwrap() = replacement;
            assert!(project_secret(invalid, true).get("confSyncManagedNonempty").is_none());
        }
    }
}
