use super::*;
use crate::authz::CenterPolicy;
use crate::config::{FedAllowRule, FedRbacConfig};
use std::sync::Arc;

fn role(rules: Vec<FedAllowRule>) -> Role {
    Role::Restricted(Arc::new(CenterPolicy::from_config(&FedRbacConfig { allow: rules })))
}

#[test]
fn deny_all_has_fixed_cardinality_and_canonical_serialization() {
    let access = snapshot(&role(Vec::new())).unwrap();
    assert_eq!(access.resources.len(), 22);
    assert!(access.resources.iter().all(|row| row.verbs.is_empty()));
    assert_eq!(access.operations.len(), 9);
    assert!(access.operations.iter().all(|operation| !operation.allowed));
    assert_eq!(access.resources[0].kind, "GatewayClass");
    assert_eq!(access.resources[0].scope, "cluster");
    assert_eq!(access.resources[2].scope, "namespaced");

    let json = serde_json::to_string(&access).unwrap();
    assert!(json.starts_with("{\"schemaVersion\":1,\"revision\":\"sha256:"));
    assert_eq!(snapshot(&role(Vec::new())).unwrap().revision, access.revision);
}

#[test]
fn explicit_write_only_policy_is_expanded_without_read_access() {
    let snapshot = snapshot(&role(vec![FedAllowRule {
        verbs: vec!["create".into(), "update".into()],
        kinds: vec!["HTTPRoute".into()],
    }]))
    .unwrap();
    let route = snapshot.resources.iter().find(|row| row.kind == "HTTPRoute").unwrap();
    assert_eq!(route.verbs, vec!["create", "update"]);
    assert!(snapshot
        .resources
        .iter()
        .filter(|row| row.kind != "HTTPRoute")
        .all(|row| row.verbs.is_empty()));
}

#[test]
fn wildcards_expand_only_bounded_resources_verbs_and_operations() {
    let snapshot = snapshot(&role(vec![FedAllowRule {
        verbs: vec!["*".into()],
        kinds: vec!["*".into()],
    }]))
    .unwrap();
    assert!(snapshot.resources.iter().all(|row| row.verbs.len() == 7));
    assert!(snapshot.operations.iter().all(|operation| operation.allowed));
}

#[test]
fn center_rbac_grants_nothing_when_omitted_null_or_empty() {
    for yaml in ["name: member", "rbac: null", "rbac: {}", "rbac: {allow: []}"] {
        let center: crate::config::CenterClientConfig = edgion_resources::yaml::from_str(yaml).unwrap();
        let policy = CenterPolicy::for_center(center.rbac.as_ref());
        let access = snapshot(&Role::Restricted(Arc::new(policy))).unwrap();
        assert!(access.resources.iter().all(|row| row.verbs.is_empty()), "{yaml}");
        assert!(access.operations.iter().all(|operation| !operation.allowed), "{yaml}");
    }
}

#[test]
fn center_explicit_grants_are_the_entire_policy() {
    let center: crate::config::CenterClientConfig = edgion_resources::yaml::from_str(
        r#"
rbac:
  allow:
    - verbs: [get, list]
      kinds: [EdgionConfigData]
    - verbs: [list, watch, failover]
      kinds: [RegionRoute]
    - verbs: [server-info]
      kinds: [NonResource]
"#,
    )
    .unwrap();
    let policy = CenterPolicy::for_center(center.rbac.as_ref());
    let access = snapshot(&Role::Restricted(Arc::new(policy))).unwrap();
    let granted: Vec<_> = access.resources.iter().filter(|row| !row.verbs.is_empty()).collect();
    assert_eq!(granted.len(), 1);
    assert_eq!(granted[0].kind, "EdgionConfigData");
    assert_eq!(granted[0].verbs, ["get", "list"]);
    let operations: Vec<_> = access
        .operations
        .iter()
        .filter(|op| op.allowed)
        .map(|op| op.name)
        .collect();
    assert_eq!(
        operations,
        [
            "regionRoute.list",
            "regionRoute.watch",
            "regionRoute.failover",
            "serverInfo"
        ]
    );
}
