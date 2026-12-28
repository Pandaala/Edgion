use super::*;
use crate::conf_mgr::sync_runtime::resource_processor::handlers::register_route_parent_gateway;
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;
use serde_json::json;
use std::sync::Arc;

thread_local! {
    static STATIC_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn find_invalid_rule_indices(route: &GRPCRoute, route_ns: &str) -> Vec<usize> {
    STATIC_SCANS.set(STATIC_SCANS.get() + 1);
    super::scan_static_rules(route, route_ns)
}

#[tokio::test]
async fn static_scans_are_bounded_per_grpc_validation_phase() {
    let ctx = make_ctx();
    let handler = GrpcRouteHandler::default();
    let mut scans = Vec::new();
    for delegated in [false, true] {
        for count in [1, 16] {
            let rule = if delegated {
                json!({"matches":[{"method":{"service":"pkg.Api"}}],
                    "backendRefs":[{"group":"gateway.networking.k8s.io","kind":"GRPCRoute","name":"child"}]})
            } else {
                json!({"matches":[{"method":{"type":"RegularExpression","method":"^List.*$"}}]})
            };
            let route = route_with_rules(json!(vec![rule; count]));
            STATIC_SCANS.set(0);
            let ProcessResult::Continue(mut parsed) = handler.parse(route, &ctx).await else {
                panic!("expected route to reach status validation");
            };
            let parse_scans = STATIC_SCANS.replace(0);
            handler.update_status(&mut parsed, &ctx, &[]);
            let status_scans = STATIC_SCANS.replace(0);
            scans.push((parse_scans, status_scans));
        }
    }
    // Ordinary parse skips static checks. Delegation and status each need one scan.
    assert_eq!(scans, [(0, 1), (0, 1), (1, 1), (1, 1)]);
}

#[tokio::test]
async fn sectionless_root_grants_follow_namespace_labels_on_shared_listener() {
    use super::super::GatewayHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::Gateway;

    let runtime = Arc::new(ControllerRuntime::default());
    let gateways = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    gateways.set_raw_store(raw.clone());
    runtime.processor_registry.register(gateways);
    raw.upsert("infra/gateway".into(), Arc::new(serde_json::from_value(json!({
        "metadata": {"namespace": "infra", "name": "gateway"},
        "spec": {"gatewayClassName": "edgion", "listeners":[
            {"name":"named","port":80,"protocol":"HTTP","hostname":"api.example.com","allowedRoutes":{"namespaces":{"from":"Selector","selector":{"matchLabels":{"team":"blue"}}}}},
            {"name":"catchall","port":80,"protocol":"HTTP","allowedRoutes":{"namespaces":{"from":"Same"}}}
        ]}
    })).unwrap()));
    let ctx = HandlerContext::new(None, None, Default::default(), 3, 20, runtime.clone());
    let handler = GrpcRouteHandler::default();
    let mut route: GRPCRoute = serde_json::from_value(json!({
        "metadata": {"namespace":"apps","name":"grpc"},
        "spec": {"parentRefs":[{"name":"gateway","namespace":"infra"}],"rules":[{}],
            "resolvedListenerGrants":[{"gatewayNamespace":"infra","gatewayName":"gateway","listenerName":"catchall","listenerKey":"0.0.0.0:80/HTTP","policyDigest":"00".repeat(32)}]}
    })).unwrap();
    for team in ["blue", "red", "blue"] {
        runtime
            .namespace_store
            .upsert(serde_json::from_value(json!({"metadata":{"name":"apps","labels":{"team":team}}})).unwrap());
        let ProcessResult::Continue(mut parsed) = handler.parse(route, &ctx).await else {
            panic!("route parse")
        };
        assert_eq!(
            runtime.gateway_route_index.get_routes_for_gateway("infra/gateway"),
            vec![(ResourceKind::GRPCRoute, "apps/grpc".into())],
            "a Namespace refresh must find the route before it computes or publishes grants"
        );
        assert!(parsed.spec.resolved_listener_grants.is_empty());
        handler.update_status(&mut parsed, &ctx, &[]);
        let active = team == "blue";
        assert_eq!(parsed.spec.resolved_listeners.is_some(), active);
        let grants = &parsed.spec.resolved_listener_grants;
        assert_eq!(grants.len(), usize::from(active));
        if let Some(grant) = grants.first() {
            assert_eq!(
                (
                    &*grant.attachment.gateway_namespace,
                    &*grant.attachment.gateway_name,
                    &*grant.attachment.listener_name
                ),
                ("infra", "gateway", "named")
            );
            assert_eq!(grant.attachment.listener_key.0, "0.0.0.0:80/HTTP");
            assert!(grant.policy_digest.is_some());
        }
        let parents = &parsed.status.as_ref().unwrap().parents;
        assert_eq!(parents.len(), 1);
        assert!(parents[0].parent_ref.section_name.is_none());
        assert_eq!(
            parents[0]
                .conditions
                .iter()
                .find(|c| c.type_ == "Accepted")
                .unwrap()
                .status,
            if active { "True" } else { "False" }
        );
        route = parsed;
    }
}

#[tokio::test]
async fn hostname_validation_clears_stale_attachments_and_recovers() {
    use super::super::GatewayHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::Gateway;

    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    processor.set_raw_store(raw.clone());
    runtime.processor_registry.register(processor);
    raw.upsert(
        "apps/gateway".into(),
        Arc::new(
            serde_json::from_value(serde_json::json!({
                "metadata": {"namespace": "apps", "name": "gateway"},
                "spec": {"gatewayClassName": "test", "listeners": [
                    {"name": "http", "port": 8080, "protocol": "HTTP"}
                ]}
            }))
            .unwrap(),
        ),
    );
    let ctx = HandlerContext::new(None, None, Default::default(), 3, 20, runtime.clone());
    let handler = GrpcRouteHandler::default();
    let mut route: GRPCRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"namespace": "apps", "name": "route"},
        "spec": {"parentRefs": [{"name": "gateway", "sectionName": "http"}], "rules": [{}]}
    }))
    .unwrap();
    for (hostnames, accepted) in [
        (None, true),
        (Some(Vec::new()), true),
        (Some(vec!["a.example.com".to_string(); 16]), true),
        (Some(vec!["a.example.com".to_string(); 17]), false),
        (Some(vec!["a.example.com".to_string()]), true),
        (Some(vec!["a.example.com".to_string(), "*".to_string()]), false),
        (Some(vec!["127.0.0.1".to_string()]), false),
        (Some(vec!["*.127.0.0.1".to_string()]), true),
        (Some(vec!["A.example.com".to_string()]), false),
        (Some(vec!["a.example.com".to_string()]), true),
    ] {
        route.spec.hostnames = hostnames;
        let errors = handler.validate(&route, &ctx);
        let ProcessResult::Continue(mut parsed) = handler.parse(route, &ctx).await else {
            panic!("invalid hostnames must retain the object for status reporting");
        };
        if !accepted {
            // A prior rule-level warning must not survive whole-route rejection.
            parsed.status.as_mut().unwrap().parents[0]
                .conditions
                .push(condition_true(
                    condition_types::PARTIALLY_INVALID,
                    condition_reasons::RULE_INVALID,
                    "Previous generation contained an invalid rule",
                    None,
                ));
        }
        handler.update_status(&mut parsed, &ctx, &errors);
        let conditions = &parsed.status.as_ref().unwrap().parents[0].conditions;
        let condition = conditions.iter().find(|c| c.type_ == "Accepted").unwrap();
        assert_eq!(condition.status, if accepted { "True" } else { "False" });
        assert_eq!(condition.reason, if accepted { "Accepted" } else { "UnsupportedValue" });
        assert_eq!(parsed.spec.resolved_listeners.is_some(), accepted);
        assert_eq!(!parsed.spec.resolved_listener_grants.is_empty(), accepted);
        if !accepted {
            assert!(parsed
                .metadata
                .annotations
                .as_ref()
                .is_none_or(|a| !a.contains_key("edgion.io/hostname-resolution")));
            assert!(!conditions
                .iter()
                .any(|c| c.type_ == "PartiallyInvalid" && c.status == "True"));
        }
        assert_eq!(
            runtime
                .attached_route_tracker
                .count_for_listener("apps/gateway", "http"),
            i32::from(accepted)
        );
        route = parsed;
    }
    route.spec.parent_refs = None;
    let ProcessResult::Continue(mut parsed) = handler.parse(route, &ctx).await else {
        panic!("parentless route must remain available for status reporting");
    };
    handler.update_status(&mut parsed, &ctx, &[]);
    assert!(parsed.spec.resolved_listeners.is_none());
    assert!(parsed.spec.resolved_listener_grants.is_empty());
    assert_eq!(
        runtime
            .attached_route_tracker
            .count_for_listener("apps/gateway", "http"),
        0
    );
}

fn make_ctx() -> HandlerContext {
    HandlerContext::new(
        None,
        None,
        TriggerChain::default(),
        3,
        20,
        Arc::new(ControllerRuntime::default()),
    )
}

fn make_ctx_with_raw_waf(namespace: &str, name: &str) -> HandlerContext {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EdgionPluginsHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::prelude_resources::EdgionPlugins;

    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        16,
        Arc::new(EdgionPluginsHandler::new()),
        runtime.clone(),
    ));
    let plugins: EdgionPlugins = serde_json::from_value(json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionPlugins",
        "metadata": {"namespace": namespace, "name": name},
        "spec": {"waf": {"policyRef": {"name": "waf-policy"}}}
    }))
    .expect("WAF fixture must deserialize");
    let raw = Arc::new(LocalRawStore::new());
    raw.upsert(format!("{namespace}/{name}"), Arc::new(plugins));
    processor.set_raw_store(raw);
    runtime.processor_registry.register(processor);
    HandlerContext::new(None, None, TriggerChain::default(), 3, 20, runtime)
}

#[tokio::test]
async fn backend_waf_is_controller_invalid_and_registered_for_requeue() {
    let ctx = make_ctx_with_raw_waf("apps", "waf");
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": {"namespace": "apps", "name": "route"},
        "spec": {"rules": [{
            "backendRefs": [{
                "name": "service", "port": 80,
                "filters": [{
                    "type": "ExtensionRef",
                    "extensionRef": {
                        "group": "edgion.io", "kind": "EdgionPlugins", "name": "waf"
                    }
                }]
            }]
        }]}
    }))
    .expect("GRPCRoute fixture must deserialize");

    let validation = GrpcRuleValidation::new(&route);
    let facts = grpc_delegation_facts(&validation, ctx.runtime());
    assert_eq!(
        find_controller_invalid_rule_indices_with(&validation, ctx.runtime(), &facts),
        vec![0]
    );
    assert!(
        backend_plugin_scope_invalid_reason(&validation, 0, ctx.runtime(), false)
            .unwrap()
            .contains("cannot contain WAF")
    );
    let accepted = backend_route_wide_scope_errors(&validation, ctx.runtime());
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].reason(), condition_reasons::UNSUPPORTED_VALUE);
    assert!(accepted[0].message().contains("rules[0]"));

    GrpcRouteHandler::register_plugin_refs(&validation, &ctx);
    let route_ref = GrpcRouteHandler::create_resource_ref(&route);
    assert_eq!(
        ctx.runtime().plugin_ref_mgr.get_dependencies(&route_ref.key()),
        vec!["apps/waf".to_string()]
    );
}

#[tokio::test]
async fn static_error_retains_backend_receipt_without_reporting_waf_scope() {
    let ctx = make_ctx_with_raw_waf("default", "waf");
    let route = route_with_rules(json!([{
        "filters": [{"type": "ExtensionRef"}],
        "backendRefs": [{"name": "svc", "port": 80, "filters": [{
            "type": "ExtensionRef",
            "extensionRef": {"group": "edgion.io", "kind": "EdgionPlugins", "name": "waf"}
        }]}]
    }]));
    let validation = GrpcRuleValidation::new(&route);
    assert!(validation.is_statically_invalid(0));
    assert!(backend_plugin_scope_invalid_reason(&validation, 0, ctx.runtime(), false).is_none());
    assert_eq!(
        ctx.runtime().plugin_ref_mgr.get_dependencies(&validation.root.key()),
        vec!["default/waf"]
    );
    assert!(backend_route_wide_scope_errors(&validation, ctx.runtime()).is_empty());
}

#[tokio::test]
async fn backend_jump_invalidates_only_its_rule() {
    use super::super::GatewayHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EdgionPluginsHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::prelude_resources::EdgionPlugins;
    use edgion_resources::resources::Gateway;

    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        16,
        Arc::new(EdgionPluginsHandler::new()),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    let plugins: EdgionPlugins = serde_json::from_value(json!({
        "apiVersion": "edgion.io/v1", "kind": "EdgionPlugins",
        "metadata": {"namespace": "default", "name": "jump"},
        "spec": {"requestPlugins": [{"type": "RegionRoute", "config": {"clusterRegionRef":{"name":"setting"}}}]}
    }))
    .unwrap();
    raw.upsert("default/jump".to_string(), Arc::new(plugins));
    processor.set_raw_store(raw);
    runtime.processor_registry.register(processor);
    let gateway_processor = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime.clone(),
    ));
    let gateway_raw = Arc::new(LocalRawStore::new());
    let gateway: Gateway = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
        "metadata": {"namespace": "default", "name": "gw"},
        "spec": {"gatewayClassName": "edgion", "listeners": [{"name": "grpc", "protocol": "HTTP", "port": 80}]}
    }))
    .unwrap();
    gateway_raw.upsert("default/gw".to_string(), Arc::new(gateway));
    gateway_processor.set_raw_store(gateway_raw);
    runtime.processor_registry.register(gateway_processor);
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 3, 20, runtime);
    let mut route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "GRPCRoute",
        "metadata": {"namespace": "default", "name": "jump-scope"},
        "spec": {"parentRefs": [{"name": "gw"}], "rules": [
            {"backendRefs": [{"name": "bad", "port": 80, "filters": [{"type": "ExtensionRef",
                "extensionRef": {"group": "edgion.io", "kind": "EdgionPlugins", "name": "jump"}}]}]},
            {"backendRefs": [{"name": "good", "port": 80}]}
        ]}
    }))
    .unwrap();
    GrpcRouteHandler::default().update_status(&mut route, &ctx, &[]);
    assert_eq!(route.spec.invalid_rule_indices.as_deref(), Some(&[0][..]));
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|condition| condition.type_ == "PartiallyInvalid"
        && condition.status == "True"
        && condition.message.contains("RegionRoute")));
    assert!(conditions
        .iter()
        .any(|condition| condition.type_ == "Accepted" && condition.status == "True"));
}

#[tokio::test]
async fn parse_ignores_authored_extension_ref_namespace_metadata() {
    let ctx = make_ctx();
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": {"namespace": "apps", "name": "route"},
        "spec": {"rules": [{
            "filters": [{"type": "ExtensionRef", "extensionRef": {
                "group": "edgion.io", "kind": "EdgionPlugins", "name": "rule", "resolvedNamespace": "injected"
            }}],
            "backendRefs": [{"name": "service", "port": 80, "filters": [{
                "type": "ExtensionRef", "extensionRef": {
                    "group": "edgion.io", "kind": "EdgionPlugins", "name": "backend", "resolvedNamespace": "injected"
                }
            }]}]
        }]}
    }))
    .expect("GRPCRoute fixture must deserialize");

    let parsed = match GrpcRouteHandler::default().parse(route, &ctx).await {
        ProcessResult::Continue(route) => route,
        other => panic!("unexpected parse result: {other:?}"),
    };
    // `resolvedNamespace` is not a field: an injected value never reaches
    // the published route.
    let published = serde_json::to_string(&parsed).unwrap();
    assert!(!published.contains("resolvedNamespace"));
    assert!(!published.contains("injected"));
}

#[tokio::test]
async fn parse_clears_stale_resolved_listeners_when_current_parent_refs_cannot_resolve() {
    let handler = GrpcRouteHandler::default();
    let ctx = make_ctx();
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": {
            "name": "test-route",
            "namespace": "default"
        },
        "spec": {
            "parentRefs": [
                {
                    "name": "missing-gateway"
                }
            ]
        }
    }))
    .expect("route should deserialize");

    let parsed = match handler.parse(route, &ctx).await {
        ProcessResult::Continue(route) => route,
        other => panic!("unexpected parse result: {other:?}"),
    };

    assert_eq!(
        parsed.spec.resolved_listeners, None,
        "stale or user-provided resolvedListeners must be cleared when current parentRefs cannot be resolved"
    );
}

fn route_with_rules(rules: serde_json::Value) -> GRPCRoute {
    serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": { "name": "t", "namespace": "default" },
        "spec": { "rules": rules }
    }))
    .expect("route should deserialize")
}

#[tokio::test]
async fn method_validation_preserves_siblings_publishes_indices_and_recovers() {
    use super::super::GatewayHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::resources::Gateway;

    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 3, 20, runtime.clone());
    let processor = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        16,
        Arc::new(GatewayHandler::new(None, None)),
        runtime,
    ));
    let raw = Arc::new(LocalRawStore::new());
    let gateway: Gateway = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1", "kind": "Gateway",
        "metadata": {"name": "gw", "namespace": "default"},
        "spec": {"gatewayClassName": "edgion", "listeners": [
            {"name": "grpc", "protocol": "HTTP", "port": 80}
        ]}
    }))
    .unwrap();
    raw.upsert("default/gw".to_string(), Arc::new(gateway));
    processor.set_raw_store(raw);
    ctx.runtime().processor_registry.register(processor);

    let mut route = route_with_rules(json!([
        {"matches": [{"method": {"method": "Get"}},
            {"method": {"type": "RegularExpression", "service": "private-marker[", "method": "Get"}}]},
        {"matches": [{"method": {}}]},
        {"matches": [{"method": {"method": "Get"}}]},
        {"matches": [{"method": {"type": "RegularExpression", "method": "^List.*$"}}]}
    ]));
    route.spec.parent_refs = Some(serde_json::from_value(json!([{"name": "gw"}])).unwrap());
    let handler = GrpcRouteHandler::default();
    let errors = validate_grpc_route_if_enabled(&route);
    assert!(errors.is_empty(), "per-rule errors must not reject valid siblings");
    route = match handler.parse(route, &ctx).await {
        ProcessResult::Continue(route) => route,
        other => panic!("unexpected parse result: {other:?}"),
    };
    handler.update_status(&mut route, &ctx, &errors);
    assert_eq!(route.spec.invalid_rule_indices.as_deref(), Some(&[0, 1][..]));
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|c| c.type_ == "Accepted" && c.status == "True"));
    assert!(conditions.iter().any(|c| c.type_ == "PartiallyInvalid"
        && c.status == "True"
        && c.message.contains("invalid regular expression")));
    assert!(!conditions.iter().any(|c| c.message.contains("private-marker")));
    let published: GRPCRoute = serde_json::from_slice(&serde_json::to_vec(&route).unwrap()).unwrap();
    assert_eq!(published.spec.invalid_rule_indices.as_deref(), Some(&[0, 1][..]));
    assert_eq!(published.spec.rules.as_ref().unwrap().len(), 4);
    assert!(published.spec.rules.as_ref().unwrap()[2].method_match_error().is_none());

    route.spec.rules.as_mut().unwrap().truncate(2);
    handler.update_status(&mut route, &ctx, &[]);
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|c| c.type_ == "Accepted"
        && c.status == "False"
        && c.reason == "UnsupportedValue"
        && c.message.contains("rules[0]")));
    assert!(!conditions.iter().any(|c| c.type_ == "PartiallyInvalid"));

    for rule in route.spec.rules.iter_mut().flatten() {
        rule.matches = None;
    }
    handler.update_status(&mut route, &ctx, &[]);
    assert!(route.spec.invalid_rule_indices.is_none());
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|c| c.type_ == "Accepted" && c.status == "True"));
    assert!(!conditions.iter().any(|c| c.type_ == "PartiallyInvalid"));
}

#[test]
fn duplicate_request_header_modifier_marks_rule_invalid() {
    let route = route_with_rules(json!([
        {
            "filters": [
                { "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": [] } },
                { "type": "RequestHeaderModifier", "requestHeaderModifier": { "remove": ["x"] } }
            ]
        }
    ]));
    assert_eq!(super::find_invalid_rule_indices(&route, "default"), vec![0]);
}

#[test]
fn response_header_policy_rejects_backend_mutation_and_preserves_request_direction() {
    let mut route = route_with_rules(json!([
        {"backendRefs": [{"name": "svc", "port": 80, "filters": [
            {"type": "ResponseHeaderModifier", "responseHeaderModifier": {"remove": ["Content-Length"]}}
        ]}]},
        {"filters": [{"type": "RequestHeaderModifier", "requestHeaderModifier": {
            "set": [{"name": "Content-Length", "value": "123"}]
        }}]}
    ]));
    assert_eq!(super::find_invalid_rule_indices(&route, "default"), vec![0]);
    route.spec.rules.as_mut().unwrap()[0].backend_refs.as_mut().unwrap()[0].filters = None;
    assert!(super::find_invalid_rule_indices(&route, "default").is_empty());
}

#[tokio::test]
async fn header_modifier_status_preserves_siblings_rejects_empty_route_and_recovers() {
    let mut route = route_with_rules(json!([
        {"filters": [{"type": "RequestHeaderModifier", "requestHeaderModifier": {
            "set": [{"name": "x-test", "value": "secret-marker\r\ninvalid"}]
        }}]},
        {"backendRefs": [{"name": "svc", "port": 80, "filters": [
            {"type": "ResponseHeaderModifier"}
        ]}]},
        {"filters": [{"type": "RequestHeaderModifier", "requestHeaderModifier": {
            "set": [{"name": "x-valid", "value": "yes"}]
        }}]}
    ]));
    route.spec.parent_refs = Some(serde_json::from_value(json!([{"name": "gw"}])).unwrap());
    let handler = GrpcRouteHandler::default();
    let ctx = make_ctx();
    register_route_parent_gateway(&ctx, "default", "gw");
    handler.update_status(&mut route, &ctx, &[]);
    assert_eq!(route.spec.invalid_rule_indices.as_deref(), Some(&[0, 1][..]));
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|c| c.type_ == "PartiallyInvalid"
        && c.status == "True"
        && c.message.starts_with("Dropped Rule")
        && c.message.contains("1 of 3 rules are active")));
    assert!(!conditions.iter().any(|c| c.message.contains("secret-marker")));

    route.spec.rules.as_mut().unwrap().truncate(2);
    handler.update_status(&mut route, &ctx, &[]);
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|c| c.type_ == "Accepted"
        && c.status == "False"
        && c.message.contains("rules[0]")
        && c.message.contains("rules[1]")));
    assert!(!conditions.iter().any(|c| c.type_ == "PartiallyInvalid"));

    route.spec.rules.as_mut().unwrap()[0].filters = None;
    route.spec.rules.as_mut().unwrap()[1].backend_refs.as_mut().unwrap()[0].filters = None;
    handler.update_status(&mut route, &ctx, &[]);
    assert!(route.spec.invalid_rule_indices.is_none());
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(!conditions.iter().any(|c| c.type_ == "PartiallyInvalid"));
    assert!(!conditions.iter().any(|c| c.message.contains("rules[0]")));
}

#[test]
fn duplicate_response_header_modifier_marks_rule_invalid() {
    let route = route_with_rules(json!([
        {
            "filters": [
                { "type": "ResponseHeaderModifier", "responseHeaderModifier": { "set": [] } },
                { "type": "ResponseHeaderModifier", "responseHeaderModifier": { "remove": ["x"] } }
            ]
        }
    ]));
    assert_eq!(super::find_invalid_rule_indices(&route, "default"), vec![0]);
}

#[test]
fn duplicate_filter_in_backend_ref_marks_rule_invalid() {
    let route = route_with_rules(json!([
        {
            "backendRefs": [
                {
                    "name": "svc-a",
                    "filters": [
                        { "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": [] } },
                        { "type": "RequestHeaderModifier", "requestHeaderModifier": { "remove": ["x"] } }
                    ]
                }
            ]
        }
    ]));
    assert_eq!(super::find_invalid_rule_indices(&route, "default"), vec![0]);
}

#[test]
fn repeated_extension_ref_is_allowed() {
    // ExtensionRef is explicitly allowed to appear multiple times.
    // ExtensionRef filters must point at a supported kind (EdgionPlugins) to be valid.
    let route = route_with_rules(json!([
        {
            "filters": [
                { "type": "ExtensionRef", "extensionRef": { "group": "edgion.io", "kind": "EdgionPlugins", "name": "a" } },
                { "type": "ExtensionRef", "extensionRef": { "group": "edgion.io", "kind": "EdgionPlugins", "name": "b" } }
            ]
        }
    ]));
    assert!(super::find_invalid_rule_indices(&route, "default").is_empty());
}

#[tokio::test]
async fn extension_ref_pairing_errors_drop_only_the_affected_grpc_rules() {
    let ctx = make_ctx();
    register_route_parent_gateway(&ctx, "default", "gw");
    let mut route = route_with_rules(json!([
        {"filters": [{"type": "ExtensionRef"}]},
        {"filters": [{"type": "RequestHeaderModifier", "extensionRef": {
            "group": "edgion.io", "kind": "EdgionPlugins", "name": "unexpected"
        }}]},
        {"backendRefs": [{"name": "svc", "port": 80, "filters": [
            {"type": "ExtensionRef"}
        ]}]},
        {"filters": [{"type": "ExtensionRef", "extensionRef": {
            "group": "edgion.io", "kind": "EdgionPlugins", "name": "valid"
        }}]}
    ]));
    route.spec.parent_refs = Some(serde_json::from_value(json!([{"name": "gw"}])).unwrap());

    assert_eq!(super::find_invalid_rule_indices(&route, "default"), vec![0, 1, 2]);
    GrpcRouteHandler::default().update_status(&mut route, &ctx, &[]);
    assert_eq!(route.spec.invalid_rule_indices.as_deref(), Some(&[0, 1, 2][..]));
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|condition| {
        condition.type_ == "PartiallyInvalid"
            && condition.status == "True"
            && condition.message.starts_with("Dropped Rule")
    }));

    route.spec.rules.as_mut().unwrap().truncate(3);
    GrpcRouteHandler::default().update_status(&mut route, &ctx, &[]);
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|condition| {
        condition.type_ == "Accepted" && condition.status == "False" && condition.message.contains("rules[0]")
    }));
    assert!(!conditions.iter().any(|condition| condition.type_ == "PartiallyInvalid"));
}

fn assert_unresolved_extension_ref(mut route: GRPCRoute, location: &str, group: &str, kind: &str) {
    let ctx = make_ctx();
    register_route_parent_gateway(&ctx, "default", "gw");
    route.spec.parent_refs = Some(serde_json::from_value(serde_json::json!([{"name": "gw"}])).unwrap());
    GrpcRouteHandler::default().update_status(&mut route, &ctx, &[]);
    assert!(route.spec.invalid_rule_indices.is_none());
    let conditions = &route.status.as_ref().unwrap().parents[0].conditions;
    assert!(conditions.iter().any(|c| c.type_ == "Accepted" && c.status == "True"));
    assert!(!conditions.iter().any(|c| c.type_ == "PartiallyInvalid"));
    let resolved = conditions.iter().find(|c| c.type_ == "ResolvedRefs").unwrap();
    assert_eq!(
        (resolved.status.as_str(), resolved.reason.as_str()),
        ("False", "InvalidKind")
    );
    assert!(resolved
        .message
        .contains(&format!("{location}: ExtensionRef kind '{kind}' (group '{group}')")));
    let owner = GrpcRouteHandler::create_resource_ref(&route);
    assert!(ctx.runtime().plugin_ref_mgr.get_dependencies(&owner.key()).is_empty());
}

#[tokio::test]
async fn extension_ref_empty_group_is_not_edgion_io() {
    let route = route_with_rules(json!([{
        "filters": [{"type": "ExtensionRef", "extensionRef": {
            "group": "", "kind": "EdgionPlugins", "name": "plugins"
        }}]
    }]));
    assert_unresolved_extension_ref(route, "rules[0].filters[0]", "", "EdgionPlugins");
}

#[test]
fn invalid_session_persistence_marks_grpc_rule_invalid() {
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": { "name": "r", "namespace": "default" },
        "spec": {
            "rules": [{
                "sessionPersistence": { "absoluteTimeout": "1d" }
            }]
        }
    }))
    .expect("route should deserialize");
    assert_eq!(super::find_invalid_rule_indices(&route, "default"), vec![0]);
}

#[tokio::test]
async fn extension_ref_unsupported_kind_retains_rule() {
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": { "name": "r", "namespace": "default" },
        "spec": {
            "rules": [{
                "filters": [{
                    "type": "ExtensionRef",
                    "extensionRef": { "group": "edgion.io", "kind": "NotAPlugin", "name": "x" }
                }]
            }]
        }
    }))
    .expect("route should deserialize");
    assert_unresolved_extension_ref(route, "rules[0].filters[0]", "edgion.io", "NotAPlugin");
}

#[tokio::test]
async fn extension_ref_unsupported_kind_retains_backend_position() {
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": { "name": "r", "namespace": "default" },
        "spec": {
            "rules": [{
                "backendRefs": [{
                    "name": "svc-a",
                    "filters": [{
                        "type": "ExtensionRef",
                        "extensionRef": { "group": "edgion.io", "kind": "NotAPlugin", "name": "x" }
                    }]
                }]
            }]
        }
    }))
    .expect("route should deserialize");
    assert_unresolved_extension_ref(route, "rules[0].backendRefs[0].filters[0]", "edgion.io", "NotAPlugin");
}

#[tokio::test]
async fn extension_ref_lb_policy_on_backend_ref_now_flagged_as_unsupported() {
    let route: GRPCRoute = serde_json::from_value(json!({
            "apiVersion": "gateway.networking.k8s.io/v1",
            "kind": "GRPCRoute",
            "metadata": { "name": "r", "namespace": "default" },
            "spec": {
                "rules": [{
                    "backendRefs": [{
                        "name": "svc-a",
                        "filters": [{
                            "type": "ExtensionRef",
                            "extensionRef": { "group": "edgion.io", "kind": "LBPolicyConsistentHash", "name": "header.x-user-id" }
                        }]
                    }]
                }]
            }
        }))
        .expect("route should deserialize");
    assert_unresolved_extension_ref(
        route,
        "rules[0].backendRefs[0].filters[0]",
        "edgion.io",
        "LBPolicyConsistentHash",
    );
}

#[test]
fn cross_level_dup_documents_intentional_conservative_scope() {
    // GRPC spec does not define cross-level (rule + backend) duplicate as conflict.
    // Same single-instance filter type appearing once in rule and once in backend is allowed.
    // This test pins the intentional scope choice — do not relax it without revisiting spec.
    let route = route_with_rules(json!([
        {
            "filters": [
                { "type": "RequestHeaderModifier", "requestHeaderModifier": { "set": [] } }
            ],
            "backendRefs": [
                {
                    "name": "svc-a",
                    "filters": [
                        { "type": "RequestHeaderModifier", "requestHeaderModifier": { "remove": ["x"] } }
                    ]
                }
            ]
        }
    ]));
    assert!(super::find_invalid_rule_indices(&route, "default").is_empty());
}

// =====================================================================
// Delegation wiring tests (mirrors http_route.rs's delegation coverage)
// =====================================================================

#[test]
fn collect_backend_ref_tuples_excludes_delegation_refs() {
    // Regression: a delegating backendRef (kind: GRPCRoute) must never
    // reach validate_backend_refs — it is not a Service backend and would
    // otherwise be flagged ResolvedRefs=False/InvalidKind on a valid
    // delegating parent.
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": { "name": "r", "namespace": "default" },
        "spec": {
            "rules": [{
                "matches": [{"method": {"service": "svc.Billing"}}],
                "backendRefs": [{
                    "group": "gateway.networking.k8s.io", "kind": "GRPCRoute",
                    "name": "child"
                }]
            }]
        }
    }))
    .expect("route should deserialize");
    assert!(
        route_backend_refs::collect_dependencies(GrpcRouteBackendRefs::from_route(&route).unwrap().authored())
            .is_empty()
    );
}

#[test]
fn collect_ref_denied_list_scans_rules() {
    let mut route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": { "name": "r", "namespace": "default" },
        "spec": { "rules": [] }
    }))
    .expect("route should deserialize");
    route.spec.rules = Some(
        serde_json::from_value(json!([{
            "matches": [{"method": {"service": "svc.Billing"}}],
            "backendRefs": [{
                "name": "svc",
                "namespace": "other-ns",
                "port": 80,
                "refDenied": {
                    "targetNamespace": "other-ns",
                    "targetName": "svc",
                    "reason": "NoMatchingReferenceGrant"
                }
            }]
        }]))
        .expect("rules fixture should deserialize"),
    );
    let list = super::collect_ref_denied_list(&route);
    assert_eq!(list.len(), 1);
    assert!(list[0].is_some(), "ref_denied on spec.rules must be picked up");
}

#[tokio::test]
async fn parse_marks_ref_denied_on_delegating_parent_siblings() {
    // A delegating parent publishes its own rules only: the non-delegating
    // sibling's ungranted cross-ns Service ref is denied on spec.rules, and
    // no flattened copy exists that could escape the denial.
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": {"name": "parent", "namespace": "infra"},
        "spec": {
            "rules": [
                {
                    "matches": [{"method": {"service": "svc.Plain"}}],
                    "backendRefs": [{"name": "secret-svc", "namespace": "secret-ns", "port": 80}]
                },
                {
                    "matches": [{"method": {"service": "svc.Billing"}}],
                    "backendRefs": [{
                        "group": "gateway.networking.k8s.io", "kind": "GRPCRoute",
                        "name": "*", "namespace": "billing"
                    }]
                }
            ]
        }
    }))
    .unwrap();

    let handler = GrpcRouteHandler::default();
    let ctx = make_ctx();
    let ProcessResult::Continue(parsed) = handler.parse(route, &ctx).await else {
        panic!("parse must continue");
    };

    let spec_br = &parsed.spec.rules.as_ref().unwrap()[0].backend_refs.as_ref().unwrap()[0];
    assert!(spec_br.ref_denied.is_some(), "spec.rules sibling must be ref_denied");
}

#[tokio::test]
async fn parse_never_marks_delegation_refs_ref_denied() {
    // Regression: a cross-namespace delegation backendRef (kind: GRPCRoute)
    // must not go through the ReferenceGrant check — delegation is
    // authorized by the parent opt-in, and a spurious ref_denied surfaced
    // as ResolvedRefs=False/RefNotPermitted on the parent status.
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": {"name": "parent", "namespace": "infra"},
        "spec": {
            "rules": [{
                "matches": [{"method": {"service": "svc.Billing"}}],
                "backendRefs": [{
                    "group": "gateway.networking.k8s.io", "kind": "GRPCRoute",
                    "name": "*", "namespace": "billing"
                }]
            }]
        }
    }))
    .unwrap();

    let handler = GrpcRouteHandler::default();
    let ctx = make_ctx();
    let result = handler.parse(route, &ctx).await;
    let ProcessResult::Continue(parsed) = result else {
        panic!("parse must continue");
    };
    let br = &parsed.spec.rules.as_ref().unwrap()[0].backend_refs.as_ref().unwrap()[0];
    assert!(
        br.ref_denied.is_none(),
        "delegation ref must not be ref_denied: {:?}",
        br.ref_denied
    );
    // And the tuple collection excludes it (no InvalidKind on status path).
    assert!(
        route_backend_refs::collect_dependencies(GrpcRouteBackendRefs::from_route(&parsed).unwrap().authored())
            .is_empty()
    );
}

#[tokio::test]
async fn parse_registers_grpc_delegation_graph_and_on_delete_removes_it() {
    // The GRPCRoute graph is a separate instance from the HTTPRoute graph,
    // so equal `ns/name` keys never collide.
    let handler = GrpcRouteHandler::default();
    let ctx = make_ctx();
    let route: GRPCRoute = serde_json::from_value(json!({
        "apiVersion": "gateway.networking.k8s.io/v1",
        "kind": "GRPCRoute",
        "metadata": {"name": "parent", "namespace": "infra"},
        "spec": {
            "rules": [{
                "matches": [{"method": {"service": "svc.Billing"}}],
                "backendRefs": [{
                    "group": "gateway.networking.k8s.io", "kind": "GRPCRoute",
                    "name": "child", "namespace": "billing"
                }]
            }]
        }
    }))
    .unwrap();

    let parsed = match handler.parse(route, &ctx).await {
        ProcessResult::Continue(route) => route,
        other => panic!("unexpected parse result: {other:?}"),
    };

    let graph = &ctx.runtime().grpc_route_delegation_graph;
    assert_eq!(graph.parents_naming("billing/child"), vec!["infra/parent".to_string()]);
    assert!(!ctx.runtime().http_route_delegation_graph.is_participant("infra/parent"));

    handler.on_delete(&parsed, &ctx).await;
    assert!(graph.parents_naming("billing/child").is_empty());
    assert!(!graph.is_participant("infra/parent"));
}

#[tokio::test]
async fn extension_owner_default_and_invalid_status_paths_never_create_forged_dependencies() {
    let ctx = make_ctx();
    let mut route: GRPCRoute = serde_json::from_value(serde_json::json!({"metadata":{"name":"extension-owner"},"spec":{"rules":[{"filters":[{"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"rule","resolvedNamespace":"forged"}}],"backendRefs":[{"name":"service","port":80,"filters":[{"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"backend"}}]}]}]}})).unwrap();
    let owner = GrpcRouteHandler::create_resource_ref(&route);
    GrpcRouteHandler::register_plugin_refs(&GrpcRuleValidation::new(&route), &ctx);
    let mut keys = ctx.runtime().plugin_ref_mgr.get_dependencies(&owner.key());
    keys.sort();
    assert_eq!(keys, vec!["default/backend", "default/rule"]);
    assert!(owner.namespace.is_none());
    route.metadata.namespace = Some("bad/ns".into());
    let invalid_owner = GrpcRouteHandler::create_resource_ref(&route);
    ctx.runtime()
        .plugin_ref_mgr
        .add_ref("stale/old".into(), invalid_owner.clone());
    GrpcRouteHandler::default().update_status(&mut route, &ctx, &[]);
    assert!(ctx
        .runtime()
        .plugin_ref_mgr
        .get_dependencies(&invalid_owner.key())
        .is_empty());
    assert!(route.spec.resolved_listeners.is_none());
    GrpcRouteHandler::register_plugin_refs(&GrpcRuleValidation::new(&route), &ctx);
    assert!(ctx
        .runtime()
        .plugin_ref_mgr
        .get_dependencies(&invalid_owner.key())
        .is_empty());
    for bad in ["", "bad/name"] {
        route.metadata.namespace = None;
        route.metadata.name = Some(bad.into());
        GrpcRouteHandler::register_plugin_refs(&GrpcRuleValidation::new(&route), &ctx);
        assert!(ctx
            .runtime()
            .plugin_ref_mgr
            .get_dependencies(&GrpcRouteHandler::create_resource_ref(&route).key())
            .is_empty());
    }
}

#[tokio::test]
async fn grpc_rule_transcoder_priority_precedes_backend_waf_and_request_id() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EdgionPluginsHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::EdgionPlugins;
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        16,
        Arc::new(EdgionPluginsHandler::new()),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    processor.set_raw_store(raw.clone());
    runtime.processor_registry.register(processor);
    let filter =
        json!({"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"bundle"}});
    let route:GRPCRoute=serde_json::from_value(json!({"metadata":{"name":"route","namespace":"apps"},"spec":{"rules":[{"filters":[filter.clone()],"backendRefs":[{"name":"service","port":80,"filters":[filter]}]}]}})).unwrap();
    for enabled in [true, false, true] {
        let plugins:EdgionPlugins=serde_json::from_value(json!({"metadata":{"namespace":"apps","name":"bundle"},"spec":{"waf":{"policyRef":{"name":"policy"}},"requestPlugins":[{"type":"RequestId","config":{}},{"type":"GrpcJsonTranscoder","enable":enabled,"config":{"descriptor":{"type":"configMapRef","name":"descriptor","key":"proto"},"services":["test.TestService"]}}]}})).unwrap();
        raw.upsert("apps/bundle".into(), Arc::new(plugins));
        let error = backend_plugin_scope_invalid_reason(&GrpcRuleValidation::new(&route), 0, &runtime, false).unwrap();
        assert_eq!(
            error,
            if enabled {
                "GrpcJsonTranscoder requires HTTPRoute rule scope"
            } else {
                "backendRefs[0] EdgionPlugins ExtensionRef cannot contain WAF; attach WAF at Global, Gateway, or Route scope"
            }
        );
    }
}

#[tokio::test]
async fn plugin_collision_status_preserves_effective_rule_and_backend_positions() {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EdgionPluginsHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::{LocalRawStore, ResourceProcessor};
    use edgion_resources::EdgionPlugins;
    let runtime = Arc::new(ControllerRuntime::default());
    let processor = Arc::new(ResourceProcessor::<EdgionPlugins>::new(
        "EdgionPlugins",
        16,
        Arc::new(EdgionPluginsHandler::new()),
        runtime.clone(),
    ));
    let raw = Arc::new(LocalRawStore::new());
    processor.set_raw_store(raw.clone());
    runtime.processor_registry.register(processor);
    let mut source = EdgionPlugins::new("plugins", Default::default());
    raw.upsert("plugins".into(), Arc::new(source.clone()));
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 3, 20, runtime);
    register_route_parent_gateway(&ctx, "default", "gateway");
    let mut route: GRPCRoute = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"route","namespace":"default"},
        "spec":{"parentRefs":[{"name":"gateway"}],"rules":[
            {"filters":[{"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"plugins"}}],
             "backendRefs":[{"name":"service","port":80,"weight":7,"filters":[{"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"plugins"}}]}]},
            {"backendRefs":[{"name":"fallback","port":80}]}
        ]}
    })).unwrap();
    let handler = GrpcRouteHandler::default();
    handler.update_status(&mut route, &ctx, &[]);
    let before_rules = serde_json::to_value(route.spec.rules.as_ref()).unwrap();
    let before_indices = route.spec.invalid_rule_indices.clone();
    let admission = |route: &GRPCRoute| {
        route
            .status
            .as_ref()
            .unwrap()
            .parents
            .iter()
            .flat_map(|p| &p.conditions)
            .filter(|c| matches!(c.type_.as_str(), "Accepted" | "PartiallyInvalid"))
            .map(|c| (c.type_.clone(), c.status.clone(), c.reason.clone(), c.message.clone()))
            .collect::<Vec<_>>()
    };
    let before_admission = admission(&route);
    source.metadata.namespace = Some("default".into());
    raw.upsert("default/plugins".into(), Arc::new(source));
    handler.update_status(&mut route, &ctx, &[]);
    assert_eq!(serde_json::to_value(route.spec.rules.as_ref()).unwrap(), before_rules);
    assert_eq!(route.spec.invalid_rule_indices, before_indices);
    assert_eq!(admission(&route), before_admission);
    let parents = &route.status.as_ref().unwrap().parents;
    assert!(parents
        .iter()
        .flat_map(|parent| parent.conditions.iter())
        .any(|condition| {
            condition.type_ == "ResolvedRefs" && condition.status == "False" && condition.message.contains("ambiguous")
        }));
    raw.remove("plugins");
    handler.update_status(&mut route, &ctx, &[]);
    assert!(!serde_json::to_string(&route.status).unwrap().contains("ambiguous"));
}
