//! Exercise the non-cfg(test) Gateway library in a dedicated test process.
use edgion_common::test_mode::{init_integration_testing_mode, is_integration_testing_mode};
use edgion_gateway::link_sys::runtime::store::{etcd_runner_exists, get_httpdns_client, LinkSysStore};
use edgion_resources::resources::link_sys::LinkSys;
use serde_json::json;
use std::collections::{HashMap, HashSet};

const KEY: &str = "test/link";

fn resource(kind: &str, config: serde_json::Value) -> HashMap<String, LinkSys> {
    let link = serde_json::from_value(json!({
        "apiVersion": "edgion.io/v1", "kind": "LinkSys",
        "metadata": {"name": "link", "namespace": "test"},
        "spec": {"type": kind, "config": config}
    }))
    .unwrap();
    HashMap::from([(KEY.to_owned(), link)])
}

#[tokio::test(flavor = "current_thread")]
async fn etcd_runtime_requires_integration_testing_mode() {
    let store = LinkSysStore::new();
    let etcd = resource("etcd", json!({"endpoints": ["http://127.0.0.1:2379"]}));
    assert!(!is_integration_testing_mode());
    store.replace_all(etcd.clone());
    assert!(store.contains(KEY));
    assert!(!etcd_runner_exists(KEY));

    store.update(resource("httpdns", json!({"preset": "aliyun"})), &HashSet::new());
    assert!(get_httpdns_client(KEY).is_some());
    store.update(etcd.clone(), &HashSet::new());
    assert!(get_httpdns_client(KEY).is_none());
    assert!(!etcd_runner_exists(KEY));
    store.rebuild_clients();
    assert!(!etcd_runner_exists(KEY));

    // Registration is synchronous. Remove the runner before yielding to any dial task.
    init_integration_testing_mode(true);
    store.replace_all(etcd);
    assert!(etcd_runner_exists(KEY));
    store.replace_all(HashMap::new());
    assert!(!etcd_runner_exists(KEY));
}
