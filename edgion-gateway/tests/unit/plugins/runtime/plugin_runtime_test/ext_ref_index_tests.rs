use super::*;
use crate::plugins::runtime::traits::session::MockPluginSession;
use edgion_resources::resources::{ForwardAuthConfig, GRPCRouteFilter, LocalObjectReference};

async fn assert_generic_config_rejection(runtime: &PluginRuntime) {
    assert!(runtime.rejects_invalid_config());
    let filter = runtime.request_plugins_iter().next().expect("rejection filter");
    assert_eq!(filter.name(), "RejectInvalidConfig");
    let mut session = MockPluginSession::new();
    let mut log = PluginLog::new(filter.name());
    assert_eq!(
        filter.run_request(&mut session, &mut log).await,
        PluginRunningResult::ErrResponse {
            status: 500,
            body: Some(bytes::Bytes::from_static(
                br#"{"message":"plugin configuration error"}"#
            )),
        }
    );
    let rendered = log.render_for_test();
    assert!(
        rendered.contains("ExtensionRef"),
        "missing static attribution: {rendered}"
    );
}

fn make_ext_ref_filter(name: &str) -> HTTPRouteFilter {
    make_ext_ref_filter_with_kind("EdgionPlugins", name)
}

fn make_ext_ref_filter_with_kind(kind: &str, name: &str) -> HTTPRouteFilter {
    HTTPRouteFilter {
        filter_type: HTTPRouteFilterType::ExtensionRef,
        request_header_modifier: None,
        response_header_modifier: None,
        request_redirect: None,
        url_rewrite: None,
        request_mirror: None,
        cors: None,
        external_auth: None,
        resolved_external_auth: None,
        extension_ref: Some(LocalObjectReference {
            group: "edgion.io".into(),
            kind: kind.into(),
            name: name.into(),
        }),
    }
}

fn make_external_auth_filter(config: ForwardAuthConfig) -> HTTPRouteFilter {
    HTTPRouteFilter {
        filter_type: HTTPRouteFilterType::ExternalAuth,
        request_header_modifier: None,
        response_header_modifier: None,
        request_redirect: None,
        url_rewrite: None,
        request_mirror: None,
        cors: None,
        external_auth: Some(edgion_resources::HTTPRouteExternalAuth::Edgion(Box::new(config))),
        resolved_external_auth: None,
        extension_ref: None,
    }
}

#[test]
fn invalid_external_auth_seals_rule_and_backend_runtimes() {
    // The default ForwardAuth target is intentionally invalid: neither a URL
    // nor a Service name is configured, so ForwardAuth::new must fail.
    let filters = vec![make_external_auth_filter(ForwardAuthConfig::default())];

    let runtimes = [
        owned_http_rule(&filters, "ns1", &MirrorTuning::default()),
        owned_http_backend(&filters, "ns1", &MirrorTuning::default()),
    ];

    for runtime in runtimes {
        assert_eq!(runtime.request_plugins_count(), 1);
        assert_eq!(
            runtime.request_plugins_iter().next().map(|filter| filter.name()),
            Some("RejectInvalidConfig")
        );
    }
}

#[tokio::test]
async fn external_auth_response_header_policy_preserves_native_runtime_defense() {
    for header in ["CoNtEnT-LeNgTh", "WWW-Authenticate", "Set-Cookie", "Content-Encoding"] {
        let config: ForwardAuthConfig = serde_json::from_value(serde_json::json!({
            "target": {"name": "auth", "port": 8080},
            "decision": {"clientHeaders": [header]}
        }))
        .unwrap();
        let filters = vec![make_external_auth_filter(config)];
        for runtime in [
            owned_http_rule(&filters, "ns1", &MirrorTuning::default()),
            owned_http_backend(&filters, "ns1", &MirrorTuning::default()),
        ] {
            assert_eq!(runtime.request_plugins_count(), 1);
            assert_eq!(
                runtime.request_plugins_iter().next().map(|filter| filter.name()),
                Some(if header == "CoNtEnT-LeNgTh" {
                    "RejectInvalidConfig"
                } else {
                    "ForwardAuth"
                })
            );
        }
    }
}

#[tokio::test]
async fn missing_extension_ref_payload_fails_closed_in_all_route_scopes() {
    let http: Vec<HTTPRouteFilter> = serde_json::from_value(serde_json::json!([
        {"type": "ExtensionRef"}
    ]))
    .expect("HTTP filter fixture must deserialize");
    let grpc: Vec<GRPCRouteFilter> = serde_json::from_value(serde_json::json!([
        {"type": "ExtensionRef"}
    ]))
    .expect("gRPC filter fixture must deserialize");

    for runtime in [
        owned_http_rule(&http, "default", &MirrorTuning::default()),
        owned_http_backend(&http, "default", &MirrorTuning::default()),
        owned_grpc_rule(&grpc, "default"),
        owned_grpc_backend(&grpc, "default"),
    ] {
        assert_generic_config_rejection(&runtime).await;
    }
}

#[test]
fn rule_scope_assigns_sequential_indices() {
    let filters = vec![make_ext_ref_filter("p1"), make_ext_ref_filter("p2")];
    let rt = owned_http_rule(&filters, "ns1", &MirrorTuning::default());
    let keys = rt.ext_ref_keys();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], Some("ns1/p1".to_string()));
    assert_eq!(keys[1], Some("ns1/p2".to_string()));
}

#[tokio::test]
async fn route_extension_times_inner_plugins_and_propagates_one_response_override() {
    use crate::plugins::runtime::conditions::rate_limit_local_outcome::RateLimitLocalOutcome;
    use crate::plugins::runtime::session_adapter::record_outcome_tests::test_session;

    let resource: EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata": {"namespace": "apps", "name": "bundle"},
        "spec": {
            "requestPlugins": [
                {"type": "RateLimitLocal", "alias": "local", "config": {
                    "rate": 100, "interval": "1h", "key": [],
                    "onLimitExceeded": "Continue", "showLimitHeaders": false
                }},
                {"type": "RateLimitRedis", "alias": "overflow", "conditions": {"run": {"allOf": [
                    {"type": "rateLimitExceeded", "pluginAlias": "local"}
                ]}}, "config": {
                    "quotas": [{"name": "default", "key": [], "policies": [
                        {"rate": 1, "interval": "1h", "algorithm": "TokenBucket"}
                    ]}],
                    "redisRef": "apps/intentionally-absent", "onRedisFailure": "Deny", "showLimitHeaders": false
                }}
            ],
            "responseHeaderPlugins": [
                {"type": "ResponseHeaderModifier", "alias": "mark", "config": {
                    "set": [{"name": "x-stage", "value": "sync"}]
                }}
            ],
            "asyncResponsePlugins": [
                {"type": "Dsl", "alias": "stop", "config": {"name": "deny", "source": "return terminate()"}},
                {"type": "Dsl", "alias": "later", "config": {"name": "unreached", "source": "return terminate()"}}
            ]
        }
    }))
    .unwrap();
    let compiled = crate::plugins::http::compile_plugins(&resource);
    assert!(compiled.is_activatable, "{:?}", compiled.preparse_errors);
    assert_eq!(compiled.plugin_runtime.rate_limit_local_outcome_slots(), 1);
    let route = owned_http_rule(&[make_ext_ref_filter("bundle")], "apps", &MirrorTuning::default());
    let mut session = test_session().await;
    let mut ctx = EdgionHttpContext::new();
    ctx.install_resolved_route_ext_refs(vec![Some(Arc::clone(&compiled.plugin_runtime))]);

    // The inner local pass must skip Redis without overwriting the enclosing outcome.
    let outer = ctx.begin_rate_limit_local_frame(1);
    assert!(ctx.set_rate_limit_local_outcome(0, RateLimitLocalOutcome::Exceeded));
    route.run_request_plugins(&mut session, &mut ctx).await;
    assert!(!ctx.plugin_terminated());
    assert_eq!(ctx.rate_limit_local_outcome(0), RateLimitLocalOutcome::Exceeded);
    ctx.end_rate_limit_local_frame(outer);

    let mut response = ResponseHeader::build(200, None).unwrap();
    route.run_upstream_response_plugins_sync(&mut session, &mut ctx, &mut response);
    assert_eq!(response.headers["x-stage"], "sync");
    route
        .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut response)
        .await;
    assert!(ctx.plugin_terminated());
    assert_eq!(ctx.take_pending_response_local_reply().unwrap().0.status, 502);
    assert_eq!(ctx.response_denial(), None);

    let stages = ctx.stage_logs();
    assert_eq!(stages.len(), 3);
    for (stage, (name, aliases)) in stages.iter().zip([
        ("request_filters", &["local", "overflow"][..]),
        ("upstream_response_filters", &["mark"][..]),
        ("upstream_responses", &["stop"][..]),
    ]) {
        assert_eq!(stage.stage, name);
        assert_eq!(stage.filters.len(), 1);
        assert_eq!(stage.filters[0].refer_to.as_deref(), Some("bundle"));
        assert_eq!(stage.filters[0].time_cost, None);
        assert_eq!(stage.edgion_plugins.len(), 1);
        let bundle = &stage.edgion_plugins[0];
        assert_eq!(bundle.name, "bundle");
        assert_eq!(bundle.logs.len(), aliases.len());
        for (log, alias) in bundle.logs.iter().zip(aliases) {
            assert_eq!(log.alias.as_deref(), Some(*alias));
            assert!(log.time_cost.is_some(), "missing time_cost for {alias}");
        }
    }
    assert!(stages[0].edgion_plugins[0].logs[1].cond_skip.is_some());
    let last = &stages[2];
    let wrapper = last.filters[0].render_for_test();
    let inner = last.edgion_plugins[0].logs[0].render_for_test();
    assert_eq!(wrapper.matches("replace response 502").count(), 1);
    assert!(!inner.contains("replace response"));
}

#[tokio::test]
async fn response_companion_charges_only_its_request_owner() {
    use crate::plugins::runtime::log::{EdgionPluginsLog, PluginLogMode, StageLogs};
    use crate::plugins::runtime::session_adapter::record_outcome_tests::test_session;

    struct Companion;
    #[async_trait::async_trait]
    impl UpstreamResponse for Companion {
        fn name(&self) -> &str {
            "Companion"
        }

        fn log_mode(&self) -> PluginLogMode<'_> {
            PluginLogMode::Companion("owner")
        }

        async fn run_upstream_response(&self, _: &mut dyn PluginSession, _: &mut PluginLog) -> PluginRunningResult {
            tokio::time::sleep(Duration::from_millis(1)).await;
            PluginRunningResult::GoodNext
        }
    }

    let mut runtime = PluginRuntime::new();
    runtime.add_upstream_response(Box::new(Companion));
    let mut session = test_session().await;
    let mut response = ResponseHeader::build(200, None).unwrap();
    let mut ctx = EdgionHttpContext::new();
    let mut owner = PluginLog::new("Companion");
    owner.set_internal_token("owner".to_owned());
    owner.time_cost = Some(7);
    ctx.push_stage_log(StageLogs {
        stage: "request_filters",
        filters: vec![PluginLog::new("Companion")],
        edgion_plugins: vec![EdgionPluginsLog {
            name: "bundle".to_owned(),
            logs: vec![owner],
        }],
    });
    runtime
        .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut response)
        .await;
    let stages = ctx.stage_logs();
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0].filters[0].time_cost, None);
    assert!(stages[0].edgion_plugins[0].logs[0].time_cost.unwrap() > 7);

    let mut ctx = EdgionHttpContext::new();
    runtime
        .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut response)
        .await;
    assert!(ctx.stage_logs().is_empty());
}

#[tokio::test]
async fn repeated_body_attachments_accumulate_once_without_chunk_allocations() {
    use crate::plugins::runtime::session_adapter::record_outcome_tests::test_session;
    let resource: EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata": {"namespace": "apps", "name": "limits"},
        "spec": {"responseBodyPlugins": [
            {"type":"BandwidthLimit", "alias":"slow", "config":{"rate":"1kb"}},
            {"type":"BandwidthLimit", "alias":"fast", "config":{"rate":"2kb"}}
        ]}
    }))
    .unwrap();
    let compiled = crate::plugins::http::compile_plugins(&resource);
    assert!(compiled.is_activatable, "{:?}", compiled.preparse_errors);
    let runtime = &compiled.plugin_runtime;
    let mut route = owned_http_rule(
        &[make_ext_ref_filter("limits"), make_ext_ref_filter("limits")],
        "apps",
        &MirrorTuning::default(),
    );
    // A direct filter appended to the same chain must follow the references.
    assert!(route
        .add_from_upstream_response_body_filters(
            resource.spec.upstream_response_body_filter_plugins.as_deref().unwrap(),
            "apps"
        )
        .is_empty());
    let mut ctx = EdgionHttpContext::new();
    ctx.install_resolved_route_ext_refs(vec![Some(runtime.clone()), Some(runtime.clone())]);
    let mut session = test_session().await;
    let mut response = ResponseHeader::build(200, None).unwrap();
    route.run_upstream_response_plugins_sync(&mut session, &mut ctx, &mut response);
    let body = Some(bytes::Bytes::from_static(&[0; 1024]));
    let before = ctx.stage_logs().len();
    let (_, stats) = crate::test_allocation_counter::count_allocation_stats(|| {
        for _ in 0..32 {
            ctx.begin_body_timing_pass();
            let delay = route.run_upstream_response_body_plugins(&mut session, &mut ctx, &body, false);
            assert_eq!(delay, Some(Duration::from_secs(1)));
        }
    });
    assert_eq!(stats.calls, 0);
    assert_eq!(ctx.stage_logs().len(), before);
    assert!(ctx.pending_edgion_plugins_log_mut(0).is_none());
    // An interrupted response may reach logging without a final body callback.
    ctx.finish_body_timings();
    ctx.finish_body_timings();
    assert_eq!(ctx.stage_logs().len(), before + 1);
    let stage = &ctx.stage_logs()[before];
    assert_eq!(stage.stage, "upstream_response_body_filters");
    assert_eq!(stage.edgion_plugins.len(), 2);
    for group in &stage.edgion_plugins {
        assert_eq!(group.name, "limits");
    }
    for logs in std::iter::once(&stage.filters).chain(stage.edgion_plugins.iter().map(|group| &group.logs)) {
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].alias.as_deref(), Some("slow"));
        assert_eq!(logs[1].alias.as_deref(), Some("fast"));
        assert!(logs
            .iter()
            .all(|log| log.name == "BandwidthLimit" && log.time_cost.is_some()));
    }

    // Convert to microseconds only once, preserving sub-microsecond samples.
    ctx.prepare_body_timings(runtime, None);
    for _ in 0..3 {
        ctx.begin_body_timing_pass();
        ctx.record_body_timing(runtime.cache_identity(), 0, Duration::from_nanos(800));
    }
    ctx.finish_body_timings();
    let sparse = ctx.stage_logs().last().unwrap();
    assert_eq!(sparse.filters.len(), 1);
    assert_eq!(sparse.filters[0].time_cost, Some(2));
}

#[test]
fn backend_scope_does_not_collect_keys() {
    let filters = vec![make_ext_ref_filter("p1")];
    let rt = owned_http_backend(&filters, "ns1", &MirrorTuning::default());
    assert!(rt.ext_ref_keys().is_empty());
}

#[test]
fn grpc_rule_scope_uses_declaring_route_namespace() {
    let filter: GRPCRouteFilter = serde_json::from_value(serde_json::json!({
        "type": "ExtensionRef",
        "extensionRef": {
            "group": "edgion.io",
            "kind": "EdgionPlugins",
            "name": "child-plugin"
        }
    }))
    .expect("gRPC ExtensionRef fixture must deserialize");
    let route: edgion_resources::GRPCRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "child", "namespace": "child"}, "spec": {"rules": [{"filters": [filter]}]}
    }))
    .unwrap();
    let runtime = PluginRuntime::from_grpcroute_filters_for_rule(&route, 0);
    assert_eq!(runtime.ext_ref_keys(), &[Some("child/child-plugin".to_string())]);
}

#[test]
fn lb_policy_kind_extension_ref_now_builds_a_filter_like_any_other_kind() {
    // The route-level extensionRef LB mechanism was removed: `LBPolicy*`
    // kinds are no longer special-cased by the plugin runtime. A
    // `LBPolicyConsistentHash` ExtensionRef is now treated exactly like any
    // other ExtensionRef filter, so it builds an ExtensionRefFilter.
    // (Routes using this kind are excluded from the data-plane route table
    // upstream at the controller's extensionRef-kind validation gate, so
    // this filter would never actually execute in production — but the
    // gateway-side runtime construction no longer knows or cares about the
    // kind.)
    let filters = vec![make_ext_ref_filter_with_kind(
        "LBPolicyConsistentHash",
        "header.x-user-id",
    )];
    let rt = owned_http_backend(&filters, "ns1", &MirrorTuning::default());
    assert_eq!(
        rt.request_plugins_count(),
        1,
        "LBPolicy* kinds are no longer special-cased; an ExtensionRefFilter is built like any other kind"
    );
}

fn owned_http_rule(
    filters: &[edgion_resources::HTTPRouteFilter],
    namespace: &str,
    tuning: &MirrorTuning,
) -> PluginRuntime {
    let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "route", "namespace": namespace}, "spec": {"rules": [{"filters": filters}]}
    }))
    .unwrap();
    PluginRuntime::from_httproute_filters_for_rule(&route, 0, tuning)
}

fn owned_http_backend(
    filters: &[edgion_resources::HTTPRouteFilter],
    namespace: &str,
    tuning: &MirrorTuning,
) -> PluginRuntime {
    let route: edgion_resources::HTTPRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "route", "namespace": namespace}, "spec": {"rules": [{"backendRefs": [{"name": "service", "port": 80, "filters": filters}]}]}
    })).unwrap();
    PluginRuntime::from_httproute_filters_for_backend(&route, 0, 0, tuning)
}

fn owned_grpc_rule(filters: &[edgion_resources::GRPCRouteFilter], namespace: &str) -> PluginRuntime {
    let route: edgion_resources::GRPCRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "route", "namespace": namespace}, "spec": {"rules": [{"filters": filters}]}
    }))
    .unwrap();
    PluginRuntime::from_grpcroute_filters_for_rule(&route, 0)
}

fn owned_grpc_backend(filters: &[edgion_resources::GRPCRouteFilter], namespace: &str) -> PluginRuntime {
    let route: edgion_resources::GRPCRoute = serde_json::from_value(serde_json::json!({
        "metadata": {"name": "route", "namespace": namespace}, "spec": {"rules": [{"backendRefs": [{"name": "service", "port": 80, "filters": filters}]}]}
    })).unwrap();
    PluginRuntime::from_grpcroute_filters_for_backend(&route, 0, 0)
}

#[test]
fn owning_extension_slots_validate_targets_and_owner_locality() {
    let base = serde_json::json!({"metadata":{"name":"route"}, "spec":{"rules":[{"filters":[
        {"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"first"}},
        {"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"bad/name"}},
        {"type":"ExtensionRef","extensionRef":{"group":"edgion.io","kind":"EdgionPlugins","name":"last"}}
    ]}]}});
    for grpc in [false, true] {
        {
            let value = base.clone();
            let runtime = if grpc {
                PluginRuntime::from_grpcroute_filters_for_rule(&serde_json::from_value(value).unwrap(), 0)
            } else {
                PluginRuntime::from_httproute_filters_for_rule(
                    &serde_json::from_value(value).unwrap(),
                    0,
                    &MirrorTuning::default(),
                )
            };
            assert_eq!(
                runtime.ext_ref_keys(),
                &[Some("default/first".into()), None, Some("default/last".into())]
            );
            assert_eq!(runtime.request_plugins_count(), 3);
            assert_eq!(runtime.upstream_response_plugins_count(), 3);
            assert_eq!(runtime.upstream_response_body_plugins_count(), 3);
            assert_eq!(runtime.upstream_response_async_plugins_count(), 3);
            assert!(runtime.invalid_extension_gate.is_some());
            assert!(!runtime.rejects_invalid_config());
        }
        for (field, value) in [
            ("name", serde_json::json!("")),
            ("name", serde_json::json!("bad/name")),
            ("group", serde_json::json!("")),
            ("group", serde_json::json!("core")),
            ("kind", serde_json::json!("Service")),
        ] {
            let mut input = base.clone();
            input["spec"]["rules"][0]["filters"][0]["extensionRef"][field] = value;
            let runtime = if grpc {
                PluginRuntime::from_grpcroute_filters_for_rule(&serde_json::from_value(input).unwrap(), 0)
            } else {
                PluginRuntime::from_httproute_filters_for_rule(
                    &serde_json::from_value(input).unwrap(),
                    0,
                    &MirrorTuning::default(),
                )
            };
            assert!(runtime.ext_ref_keys()[0].is_none());
        }
        for (field, value) in [("name", ""), ("name", "bad/name"), ("namespace", "UPPER")] {
            let mut input = base.clone();
            input["metadata"][field] = serde_json::json!(value);
            let runtime = if grpc {
                PluginRuntime::from_grpcroute_filters_for_rule(&serde_json::from_value(input).unwrap(), 0)
            } else {
                PluginRuntime::from_httproute_filters_for_rule(
                    &serde_json::from_value(input).unwrap(),
                    0,
                    &MirrorTuning::default(),
                )
            };
            assert!(runtime.rejects_invalid_config());
            assert!(runtime.ext_ref_keys().is_empty());
        }
    }
    let route: edgion_resources::HTTPRoute = serde_json::from_value(base).unwrap();
    assert!(
        PluginRuntime::from_httproute_filters_for_rule(&route, 9, &MirrorTuning::default()).rejects_invalid_config()
    );
    assert!(
        PluginRuntime::from_httproute_filters_for_backend(&route, 0, 9, &MirrorTuning::default())
            .rejects_invalid_config()
    );
}

#[tokio::test]
async fn invalid_effective_backend_extension_rejects_without_any_target_query() {
    for grpc in [false, true] {
        for (field, value) in [("name", ""), ("name", "bad/name"), ("group", ""), ("kind", "Secret")] {
            let mut reference = serde_json::json!({"group":"edgion.io","kind":"EdgionPlugins","name":"decoy"});
            reference[field] = serde_json::json!(value);
            let source = serde_json::json!({"metadata":{"name":"route","namespace":"default"},"spec":{"rules":[{"backendRefs":[{"name":"service","port":80,"filters":[{"type":"ExtensionRef","extensionRef":reference}]}]}]}});
            let runtime = if grpc {
                PluginRuntime::from_grpcroute_filters_for_backend(&serde_json::from_value(source).unwrap(), 0, 0)
            } else {
                PluginRuntime::from_httproute_filters_for_backend(
                    &serde_json::from_value(source).unwrap(),
                    0,
                    0,
                    &MirrorTuning::default(),
                )
            };
            assert!(runtime.ext_ref_keys().is_empty());
            assert!(runtime.invalid_extension_gate.is_none());
            assert!(!runtime.rejects_invalid_config());
            assert_eq!(runtime.request_plugins_count(), 1);
            let mut session = MockPluginSession::new();
            session.expect_resolved_route_ext_ref().never();
            session.expect_pinned_backend_ext_ref().never();
            session.expect_is_grpc_request().once().return_const(grpc);
            if !grpc {
                session.expect_set_response_header().once().returning(|name, value| {
                    assert_eq!((name, value), ("Content-Type", "application/json"));
                    Ok(())
                });
            }
            let filter = runtime.request_plugins_iter().next().unwrap();
            let mut log = PluginLog::new(filter.name());
            assert_eq!(
                filter.run_request(&mut session, &mut log).await,
                PluginRunningResult::ErrResponse {
                    status: 500,
                    body: (!grpc).then(|| bytes::Bytes::from_static(br#"{"message":"Internal gateway error"}"#)),
                }
            );
            assert!(log.render_for_test().contains("extension ref target not supported"));
        }
    }
}
