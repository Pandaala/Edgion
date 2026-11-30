use super::find_cache_identity;
use serde_json::json;

#[test]
fn bare_default_and_other_namespaces_are_distinct_cache_keys() {
    let bare = json!({"metadata":{"name":"checkout"}});
    let default = json!({"metadata":{"name":"checkout","namespace":"default"}});
    let other = json!({"metadata":{"name":"checkout","namespace":"shop"}});

    assert_eq!(
        find_cache_identity(vec![bare.clone()], Some("default"), "checkout"),
        None
    );
    assert_eq!(find_cache_identity(vec![default.clone()], None, "checkout"), None);
    let entries = vec![other.clone(), default.clone(), bare.clone()];
    for (namespace, expected) in [(None, bare), (Some("default"), default), (Some("shop"), other)] {
        assert_eq!(
            find_cache_identity(entries.clone(), namespace, "checkout"),
            Some(expected)
        );
    }
}
