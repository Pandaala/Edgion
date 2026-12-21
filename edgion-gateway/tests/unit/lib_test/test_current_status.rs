//! Processed-resource fixtures with explicit Controller-owned status projections.

use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

/// Feed the real cold TCP matcher without publishing process-wide Gateway state.
pub(crate) fn tcp_listener(
    port: u16,
    owners: &[(&str, &str, &str)],
) -> crate::runtime::store::listener_gateway_info::TestListenerIndexGuard {
    use crate::runtime::store::listener_gateway_info::{ListenerGatewayInfoStore, TestListenerIndexGuard};
    let gateways: Vec<_> = owners
        .iter()
        .map(|(namespace, gateway, section)| {
            from_value(json!({
                "metadata": {"namespace":namespace, "name":gateway},
                "spec":{"gatewayClassName":"shared", "listeners":[{"name":section,"protocol":"TCP","port":port}]}
            }))
            .unwrap()
        })
        .collect();
    let store = ListenerGatewayInfoStore::new();
    store.rebuild_with_isolation(&gateways, Default::default());
    let key = edgion_resources::ListenerKey::new(([0, 0, 0, 0], port).into(), "TCP");
    let index = store.get_index(&key);
    TestListenerIndexGuard::install(key, index)
}

/// Deserialize a fixture representing a completed Controller publication.
/// Raw-input and missing-projection tests must use ordinary serde instead.
pub(crate) fn from_value<T: DeserializeOwned>(mut value: Value) -> serde_json::Result<T> {
    let kind = value.get("kind").and_then(Value::as_str).unwrap_or_else(|| {
        if value["spec"].get("resolvedStatusController").is_some() {
            "HTTPRoute"
        } else if value["spec"].get("gatewayClassName").is_some() {
            "Gateway"
        } else {
            ""
        }
    });
    let http = kind == "HTTPRoute";
    let current = match kind {
        "HTTPRoute" | "GRPCRoute" | "TCPRoute" | "UDPRoute" | "TLSRoute" => {
            let owner = value["spec"]["resolvedStatusController"]
                .as_str()
                .unwrap_or("edgion.io/gateway-controller");
            let parents: Vec<_> = value["spec"]["parentRefs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|parent| {
                    json!({
                        "parentRef": parent,
                        "controllerName": owner,
                        "conditions": [accepted_condition()]
                    })
                })
                .collect();
            Some(json!({"parents": parents}))
        }
        "Gateway" => {
            let listeners: Vec<_> = value["spec"]["listeners"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|listener| {
                    json!({
                        "name": listener["name"], "supportedKinds": [], "attachedRoutes": 0,
                        "conditions": [accepted_condition()]
                    })
                })
                .collect();
            Some(json!({"listeners": listeners}))
        }
        "EdgionAcme" => Some(json!({})),
        _ => None,
    };
    // Most processed HTTP fixtures model one default-policy "http" listener
    // on port 80. Multi-listener and policy tests provide the actual grants.
    if http && value["spec"].get("resolvedListenerGrants").is_none() {
        let mut grants = Vec::new();
        let route_ns = value["metadata"]["namespace"].as_str().unwrap_or("default");
        for parent in value["spec"]["parentRefs"].as_array().into_iter().flatten() {
            if parent["kind"].as_str().unwrap_or("Gateway") != "Gateway" {
                continue;
            }
            let Some(name) = parent["name"].as_str() else { continue };
            let key = edgion_resources::ListenerKey("0.0.0.0:80/HTTP".into());
            grants.push(listener_grant(
                parent["namespace"].as_str().unwrap_or(route_ns),
                name,
                parent["sectionName"].as_str().unwrap_or("http"),
                key,
            ));
        }
        value["spec"]["resolvedListenerGrants"] = serde_json::to_value(grants)?;
    }
    if let Some(current) = current {
        if value["spec"].get("currentStatus").is_none() {
            value["spec"]["currentStatus"] = value
                .get("status")
                .filter(|status| !status.is_null())
                .cloned()
                .unwrap_or(current);
        }
    }
    serde_json::from_value(value)
}

/// Complete a typed fixture at its construction boundary, not at consumption.
pub(crate) fn processed<T: Serialize + DeserializeOwned>(value: T) -> T {
    from_value(serde_json::to_value(value).expect("fixture serializes")).expect("processed fixture deserializes")
}

fn accepted_condition() -> Value {
    json!({"type": "Accepted", "status": "True", "reason": "Accepted", "message": "",
        "lastTransitionTime": "2026-09-21T00:00:00Z"})
}

/// One explicit logical grant issued by a fixture Controller.
pub(crate) fn listener_grant(
    namespace: &str,
    gateway: &str,
    listener: &str,
    key: edgion_resources::ListenerKey,
) -> edgion_resources::resources::gateway::RouteListenerGrant {
    edgion_resources::resources::gateway::RouteListenerGrant {
        attachment: edgion_resources::resources::common::RouteListenerAttachment {
            gateway_namespace: namespace.to_string(),
            gateway_name: gateway.to_string(),
            listener_name: listener.to_string(),
            listener_key: key,
        },
        policy_digest: edgion_resources::resources::gateway::ListenerPolicyDigest::from_policy(None),
    }
}
