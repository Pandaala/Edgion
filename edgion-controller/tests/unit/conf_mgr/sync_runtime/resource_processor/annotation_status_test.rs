use super::*;
use crate::conf_mgr::sync_runtime::resource_processor::{
    handlers::{GatewayHandler, HttpRouteHandler},
    HandlerContext, ProcessorHandler,
};
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::{Gateway, HTTPRoute};
use std::sync::Arc;

#[tokio::test]
async fn annotation_warning_on_owned_parents_clears_without_generation_change() {
    let ctx = HandlerContext::new(
        None,
        None,
        Default::default(),
        3,
        20,
        Arc::new(ControllerRuntime::default()),
    );
    let handler = HttpRouteHandler::default();
    let mut route: HTTPRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "route", "namespace": "apps", "generation": 3},
        "spec": {"parentRefs": [{"name": "one"}, {"name": "two"}], "rules": [{}]},
        "status": {"parents": [{"parentRef": {"name": "one"}, "controllerName": "example.com/foreign", "conditions": []}]}
    })).unwrap();
    handler.update_status(&mut route, &ctx, &[]);
    let baseline = route.status.clone().unwrap();
    assert_eq!(baseline.parents.len(), 3);
    route.metadata.annotations = Some(std::collections::BTreeMap::from([(
        "edgion.io/mirror-max-buffered-bytes".into(),
        "private-value".into(),
    )]));
    handler.update_status(&mut route, &ctx, &[]);
    let warned = route.status.clone().unwrap();
    for parent in &warned.parents {
        if parent.controller_name == "example.com/foreign" {
            assert!(parent.conditions.is_empty());
        } else {
            let warning = parent
                .conditions
                .iter()
                .find(|c| c.type_ == INVALID_ANNOTATION)
                .unwrap();
            assert_eq!(warning.status, "True");
            assert_eq!(warning.observed_generation, Some(3));
            assert!(warning.message.contains("mirror-max-buffered-bytes"));
            assert!(!warning.message.contains("private-value"));
        }
    }
    handler.update_status(&mut route, &ctx, &[]);
    assert_eq!(route.status.as_ref().unwrap().parents, warned.parents);
    route
        .metadata
        .annotations
        .as_mut()
        .unwrap()
        .insert("edgion.io/mirror-max-buffered-bytes".into(), "1MiB".into());
    handler.update_status(&mut route, &ctx, &[]);
    assert_eq!(route.status.unwrap().parents, baseline.parents);
}

#[tokio::test]
async fn annotation_warning_on_gateway_is_advisory_and_removable() {
    let ctx = HandlerContext::new(
        None,
        None,
        Default::default(),
        3,
        20,
        Arc::new(ControllerRuntime::default()),
    );
    let handler = GatewayHandler::new(None, None);
    let mut gateway: Gateway = serde_json::from_value(serde_json::json!({
        "metadata": {"name":"edge", "namespace":"apps", "annotations":{"edgion.io/enable-htp2":"true"}},
        "spec": {"gatewayClassName":"test", "listeners":[{"name":"http","protocol":"HTTP","port":80}]}
    }))
    .unwrap();
    handler.update_status(&mut gateway, &ctx, &[]);
    let conditions = gateway.status.as_ref().unwrap().conditions.as_ref().unwrap();
    assert!(conditions
        .iter()
        .any(|c| c.type_ == INVALID_ANNOTATION && c.message.contains("enable-htp2")));
    assert!(conditions.iter().any(|c| c.type_ == "Accepted" && c.status == "True"));
    gateway.metadata.annotations = None;
    handler.update_status(&mut gateway, &ctx, &[]);
    assert!(!gateway
        .status
        .unwrap()
        .conditions
        .unwrap()
        .iter()
        .any(|c| c.type_ == INVALID_ANNOTATION));
}

#[test]
fn annotation_warning_yields_capacity_to_other_conditions() {
    let warning = condition_true(INVALID_ANNOTATION, "InvalidAnnotation", "invalid", None);
    let mut conditions = (0..8)
        .map(|i| condition_true(&format!("Other{i}"), "Other", "test", None))
        .collect::<Vec<_>>();
    let full = conditions.clone();
    apply(&mut conditions, Some(&warning));
    assert_eq!(conditions, full);
    conditions.push(warning.clone());
    apply(&mut conditions, Some(&warning));
    assert_eq!(conditions, full);
}
