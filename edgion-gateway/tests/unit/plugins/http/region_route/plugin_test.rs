use super::*;
use crate::plugins::http::plugin_store::compile_plugins;
use crate::plugins::runtime::log::PluginLog;
use crate::plugins::runtime::traits::session::MockPluginSession;
use crate::plugins::runtime::traits::test_helpers::setup_header_mocks;
use edgion_resources::common::{KeyGet, KeySet};
use edgion_resources::resources::edgion_plugins::{
    EdgionPlugin, EdgionPlugins, HashCalcConfig, RegionDef, RegionRouteConfig, RequestFilterEntry,
};

fn make_region(name: &str, low: u16, high: u16, endpoint: &str) -> RegionDef {
    RegionDef {
        name: name.to_string(),
        hash_range: [low, high],
        backend_endpoint: endpoint.to_string(),
        tls: false,
        failover_to: None,
    }
}

/// `lookup_by_hash` returns the first region whose hash_range covers the given value.
#[test]
fn lookup_by_hash_returns_correct_region() {
    let regions = [make_region("r1", 0, 499, "h1:80"), make_region("r2", 500, 999, "h2:80")];
    assert_eq!(
        RegionRoute::lookup_by_hash(&regions, 0).map(|(_, r)| r.name.as_str()),
        Some("r1")
    );
    assert_eq!(
        RegionRoute::lookup_by_hash(&regions, 499).map(|(_, r)| r.name.as_str()),
        Some("r1")
    );
    assert_eq!(
        RegionRoute::lookup_by_hash(&regions, 500).map(|(_, r)| r.name.as_str()),
        Some("r2")
    );
    assert_eq!(
        RegionRoute::lookup_by_hash(&regions, 999).map(|(_, r)| r.name.as_str()),
        Some("r2")
    );
}

#[test]
fn supported_hash_algorithms_keep_their_existing_vectors() {
    let modulo = NonZeroU16::new(1000).unwrap();
    assert_eq!(compute_hash("routing-key", &HashAlgorithm::Crc32, modulo), 554);
    assert_eq!(compute_hash("routing-key", &HashAlgorithm::Sha256, modulo), 5);
}

/// `apply_failover_redirect` with a valid target returns the target region.
#[test]
fn apply_failover_redirect_follows_one_level() {
    let regions = [
        RegionDef {
            name: "primary".to_string(),
            hash_range: [0, 499],
            backend_endpoint: "h1:80".to_string(),
            tls: false,
            failover_to: Some("backup".to_string()),
        },
        RegionDef {
            name: "backup".to_string(),
            hash_range: [500, 749],
            backend_endpoint: "h2:80".to_string(),
            tls: false,
            failover_to: Some("last".to_string()),
        },
        RegionDef {
            name: "last".to_string(),
            hash_range: [750, 999],
            backend_endpoint: "h3:80".to_string(),
            tls: false,
            failover_to: None,
        },
    ];
    let mut log = PluginLog::new("RegionRoute");
    let (_, r) = RegionRoute::apply_failover_redirect(&regions, 0, &regions[0], &mut log);
    assert_eq!(r.name, "backup");
}

/// `apply_failover_redirect` with a self-referencing `failoverTo` returns the original.
#[test]
fn apply_failover_redirect_self_ref_returns_original() {
    let regions = [RegionDef {
        name: "only".to_string(),
        hash_range: [0, 999],
        backend_endpoint: "h1:80".to_string(),
        tls: false,
        failover_to: Some("only".to_string()),
    }];
    let mut log = PluginLog::new("RegionRoute");
    let (_, r) = RegionRoute::apply_failover_redirect(&regions, 0, &regions[0], &mut log);
    assert_eq!(r.name, "only");
}

/// `apply_failover_redirect` with an unknown target returns the original.
#[test]
fn apply_failover_redirect_unknown_target_returns_original() {
    let regions = [RegionDef {
        name: "a".to_string(),
        hash_range: [0, 999],
        backend_endpoint: "h1:80".to_string(),
        tls: false,
        failover_to: Some("nonexistent".to_string()),
    }];
    let mut log = PluginLog::new("RegionRoute");
    let (_, r) = RegionRoute::apply_failover_redirect(&regions, 0, &regions[0], &mut log);
    assert_eq!(r.name, "a");
}

#[tokio::test]
async fn route_to_records_success_outcome_with_region_name() {
    let config = RegionRouteConfig {
        // Distinct from the target region so the local-passthrough branch
        // (which does not call set_upstream_jump) is not taken.
        ..Default::default()
    };
    let plugin = RegionRoute {
        writeback_log_targets: String::new(),
        name: "RegionRoute".to_string(),
        init_error: None,
        base: Arc::new(config),
        setting_key: None,
    };
    let region = make_region("us-east", 0, 999, "10.0.0.5:9090");

    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(crate::EdgionHttpContext::new());
    setup_header_mocks(&mut session, &[]);
    session
        .expect_set_upstream_jump()
        .withf(|target, priority, host| {
            *priority == 100
                && host.is_none()
                && match target {
                    UpstreamJumpTarget::External(jump) => jump.upstream_read_timeout_override.is_none(),
                    _ => false,
                }
        })
        .return_const(SetJumpOutcome::Set);
    session
        .expect_record_upstream_success()
        .withf(|v| v == "us-east")
        .times(1)
        .return_const(());

    let mut log = PluginLog::new("RegionRoute");
    let result = plugin.route_to(&mut session, &region, "local", &mut log).await;
    assert_eq!(result, PluginRunningResult::GoodNext);
}

/// `route_to` on a local-region pass-through (the setting matches the target,
/// no jump is set) must still record a `Success` dye outcome with the target
/// region's name — the value the deleted `apply_dye_headers` call used to pass
/// at this same branch (old comment: "The request WAS routed to a region, so
/// it is dyed like a jump.").
#[tokio::test]
async fn route_to_local_region_pass_records_success_outcome_with_region_name() {
    let config = RegionRouteConfig {
        // Same as the target region so the local-passthrough branch is taken
        // (no set_upstream_jump call).
        ..Default::default()
    };
    let plugin = RegionRoute {
        writeback_log_targets: String::new(),
        name: "RegionRoute".to_string(),
        init_error: None,
        base: Arc::new(config),
        setting_key: None,
    };
    let region = make_region("us-east", 0, 999, "10.0.0.5:9090");

    let mut session = MockPluginSession::new();
    session
        .expect_record_outcome()
        .withf(|o, v| *o == DyeOutcome::Success && v == "us-east")
        .times(1)
        .return_const(());
    // No `expect_header_value()` / `expect_set_upstream_jump()`: the local
    // pass-through branch returns before either is reached.

    let mut log = PluginLog::new("RegionRoute");
    let result = plugin.route_to(&mut session, &region, "us-east", &mut log).await;
    assert_eq!(result, PluginRunningResult::GoodNext);
}

/// A jump rejected by an earlier plugin (`SetJumpOutcome::Rejected`) must NOT
/// record a configuration rejection: jump ownership remains with the earlier plugin.
#[tokio::test]
async fn route_to_rejected_jump_records_no_outcome() {
    let config = RegionRouteConfig { ..Default::default() };
    let plugin = RegionRoute {
        writeback_log_targets: String::new(),
        name: "RegionRoute".to_string(),
        init_error: None,
        base: Arc::new(config),
        setting_key: None,
    };
    let region = make_region("us-east", 0, 999, "10.0.0.5:9090");

    let mut session = MockPluginSession::new();
    session.expect_ctx().return_const(crate::EdgionHttpContext::new());
    setup_header_mocks(&mut session, &[]);
    session
        .expect_set_upstream_jump()
        .return_const(SetJumpOutcome::Rejected);
    // No `expect_record_outcome()` at all: any call panics the mock.

    let mut log = PluginLog::new("RegionRoute");
    let result = plugin.route_to(&mut session, &region, "local", &mut log).await;
    assert_eq!(result, PluginRunningResult::GoodNext);
}

// Detached fixture convenience is confined to this mirrored test module.
impl RegionRoute {
    pub(crate) fn create(config: &RegionRouteConfig, namespace: &str) -> Box<dyn RequestFilter> {
        let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "fixture", "namespace": namespace},
            "spec": {"requestPlugins": [{"type": "RegionRoute", "config": config}]}
        }))
        .unwrap();
        Self::create_bound(HttpConfigDataEntry::from_plugins(&owner, 0).unwrap()).unwrap()
    }
}

#[test]
fn owning_region_invalid_target_retains_policy_but_invalid_owner_is_rejected() {
    for reference in [
        serde_json::json!({"name":"bad/name"}),
        serde_json::json!({"name":"overlay","namespace":""}),
    ] {
        let config = RegionRouteConfig {
            cluster_region_ref: serde_json::from_value(reference).unwrap(),
            ..Default::default()
        };
        let owner: EdgionPlugins=serde_json::from_value(serde_json::json!({"metadata":{"name":"region"},"spec":{"requestPlugins":[{"type":"RegionRoute","config":config}]}})).unwrap();
        let entry = HttpConfigDataEntry::from_plugins(&owner, 0).unwrap();
        assert!(entry.field().unwrap().runtime_key().is_err());
        assert!(RegionRoute::create_bound(entry).is_some());
        assert!(RegionRoute::create_inline(&config).is_none());
        let mut owner = owner;
        owner.metadata.namespace = Some(String::new());
        assert!(RegionRoute::create_bound(HttpConfigDataEntry::from_plugins(&owner, 0).unwrap()).is_none());
    }
}

#[test]
fn extracted_route_values_preserve_source_order_and_ownership() {
    let plugin = RegionRoute {
        writeback_log_targets: String::new(),
        name: "RegionRoute".to_string(),
        init_error: None,
        base: Arc::new(RegionRouteConfig::default()),
        setting_key: None,
    };
    for source in [
        KeyGet::Header {
            name: "x-region".to_string(),
        },
        KeyGet::Query {
            name: "region".to_string(),
        },
        KeyGet::Cookie {
            name: "region".to_string(),
        },
        KeyGet::Ctx {
            name: "region".to_string(),
        },
        KeyGet::Path,
        KeyGet::RemoteIpAndPath,
    ] {
        let sources = [
            KeyGet::Header {
                name: "x-empty".to_string(),
            },
            source,
            KeyGet::Method,
        ];
        let mut headers = http::HeaderMap::new();
        headers.insert("x-empty", http::HeaderValue::from_static(""));
        headers.insert("x-region", http::HeaderValue::from_static("selected"));
        headers.insert(http::header::COOKIE, http::HeaderValue::from_static("region=selected"));
        let mut session = MockPluginSession::new();
        session.expect_request_header_map().return_const(headers);
        session.expect_get_query_param_ref().return_const(Some("selected"));
        session.expect_get_ctx_var_ref().return_const(Some("selected"));
        session.expect_get_path().return_const("selected".to_string());
        session.expect_get_method().times(0);
        let composite = matches!(sources[1], KeyGet::RemoteIpAndPath);
        if composite {
            session
                .expect_key_get()
                .withf(|key| matches!(key, KeyGet::RemoteIpAndPath))
                .times(1)
                .return_const(Some("selected".to_string()));
        } else {
            session.expect_key_get().times(0);
        }
        let (value, selected) = plugin.extract_first(&session, &sources).unwrap();
        assert_eq!(value, "selected");
        assert_eq!(matches!(value, Cow::Owned(_)), composite);
        assert!(std::ptr::eq(selected, &sources[1]));
    }
}

#[tokio::test]
async fn borrowed_direct_and_configured_map_routes_preserve_selection() {
    use edgion_resources::resources::edgion_plugins::plugin_configs::RouteByKeyConfMatchMeta;
    use std::collections::HashMap;
    for mode in ["direct", "override", "bypass"] {
        let selected = if mode == "override" { "other" } else { "local" };
        let config = RegionRouteConfig {
            key_get: vec![KeyGet::Header {
                name: "x-key".to_string(),
            }],
            route_rules: vec![if mode == "direct" {
                RouteRule::RouteByDirectRegion {
                    key_from: vec![KeyGet::Header {
                        name: "x-region".to_string(),
                    }],
                }
            } else {
                RouteRule::RouteByKeyConfMatch {
                    match_map: HashMap::from([("key".to_string(), "local".to_string())]),
                }
            }],
            route_by_key_conf_match: Some(RouteByKeyConfMatchMeta {
                match_map: HashMap::from([("key".to_string(), "other".to_string())]),
                bypass_cluster_keys: if mode == "bypass" {
                    vec!["key".to_string()]
                } else {
                    vec![]
                },
            }),
            cluster_region_ref: install_setting(
                selected,
                vec![
                    make_region("local", 0, 499, "local:80"),
                    make_region("other", 500, 999, "other:80"),
                ],
            ),
            ..Default::default()
        };
        let plugin = RegionRoute::create(&config, "default");
        let mut session = MockPluginSession::new();
        setup_header_mocks(&mut session, &[("x-region", "local"), ("x-key", "key")]);
        session.expect_key_get().times(0);
        session
            .expect_record_outcome()
            .withf(move |outcome, name| *outcome == DyeOutcome::Success && name == selected)
            .times(1)
            .return_const(());
        assert_eq!(
            plugin
                .run_request(&mut session, &mut PluginLog::new("RegionRoute"))
                .await,
            PluginRunningResult::GoodNext
        );
    }
}

#[tokio::test]
async fn regional_priority_only_arbitrates_remote_forwarding() {
    let config = RegionRouteConfig {
        route_rules: vec![RouteRule::RouteByDirectRegion {
            key_from: vec![KeyGet::Header {
                name: "x-region".into(),
            }],
        }],
        cluster_region_ref: install_setting(
            "local",
            vec![
                make_region("local", 0, 499, "local:80"),
                make_region("remote", 500, 999, "remote:80"),
            ],
        ),
        ..Default::default()
    };
    let default_priority = config.upstream_priority;
    assert_eq!(default_priority, 100);
    let mut config = config;
    // Regional priority, incumbent priority, gRPC request, matched GRPCRoute.
    for (region, priority, current, grpc_request, grpc_route) in [
        ("local", default_priority, 101, false, false),
        ("remote", default_priority, 100, false, false),
        ("remote", default_priority, 101, false, false),
        ("remote", default_priority, 0, false, false),
        ("remote", 0, 0, false, false),
        ("remote", 101, 100, false, false),
        ("remote", 101, 100, true, false),
        ("local", default_priority, 0, true, true),
        ("remote", default_priority, 0, true, true),
    ] {
        config.upstream_priority = priority;
        let plugin = RegionRoute::create(&config, "default");
        let mut ctx = crate::EdgionHttpContext::new();
        let target = UpstreamJumpTarget::Internal(crate::InternalJumpPreset {
            backend_ref_name: "selected".into(),
            backend_ref_namespace: None,
        });
        ctx.request_info.is_grpc_request = grpc_request;
        ctx.is_grpc_route_matched = grpc_route;
        if !grpc_route {
            ctx.try_set_jump(target, current, None);
        }
        let mut session = MockPluginSession::new();
        session.expect_ctx().return_const(ctx);
        setup_header_mocks(&mut session, &[("x-region", region)]);
        if region == "local" {
            session
                .expect_record_outcome()
                .withf(|outcome, name| *outcome == DyeOutcome::Success && name == "local")
                .times(1)
                .return_const(());
        } else if !grpc_route && current < priority {
            session
                .expect_set_upstream_jump()
                .withf(move |target, published, host| {
                    *published == priority
                        && host.is_none()
                        && matches!(target, UpstreamJumpTarget::External(jump) if jump.domain == "remote")
                })
                .times(1)
                .return_const(SetJumpOutcome::Set);
            session
                .expect_record_upstream_success()
                .withf(|name| name == "remote")
                .times(1)
                .return_const(());
        }
        let mut log = PluginLog::new("RegionRoute");
        assert_eq!(
            plugin.run_request(&mut session, &mut log).await,
            PluginRunningResult::GoodNext
        );
        assert_eq!(log.contains("skip grpc"), grpc_route && region == "remote");
        assert_eq!(
            log.contains("Skip upstream priority"),
            region == "remote" && !grpc_route && current >= priority
        );
    }
}

#[tokio::test]
async fn borrowed_hash_input_preserves_passthrough_and_writeback() {
    for passthrough in [false, true] {
        let config = RegionRouteConfig {
            key_get: vec![KeyGet::Header {
                name: "x-key".to_string(),
            }],
            hash_key_get: Some(vec![KeyGet::Header {
                name: "x-hash".to_string(),
            }]),
            hash_calc: Some(HashCalcConfig {
                algorithm: HashAlgorithm::Crc32,
                modulo: 1000,
                write_back: vec![KeySet::Ctx {
                    name: "route-hash".to_string(),
                }],
            }),
            route_rules: vec![RouteRule::RouteByHashRange],
            cluster_region_ref: install_setting("local", vec![make_region("local", 0, 999, "local:80")]),
            ..Default::default()
        };
        let plugin = RegionRoute::create(&config, "default");
        let mut session = MockPluginSession::new();
        setup_header_mocks(
            &mut session,
            &[
                ("x-key", "routing-key"),
                ("x-hash", if passthrough { "5" } else { "invalid" }),
            ],
        );
        session.expect_key_get().times(0);
        if passthrough {
            session.expect_key_set().times(0);
        } else {
            session
                .expect_key_set()
                .withf(|target, value| {
                    matches!(target, KeySet::Ctx { name } if name == "route-hash") && value.as_deref() == Some("554")
                })
                .times(1)
                .returning(|_, _| Ok(()));
        }
        session
            .expect_record_outcome()
            .withf(|outcome, name| *outcome == DyeOutcome::Success && name == "local")
            .times(1)
            .return_const(());
        assert_eq!(
            plugin
                .run_request(&mut session, &mut PluginLog::new("RegionRoute"))
                .await,
            PluginRunningResult::GoodNext
        );
    }
}

fn writeback_config(targets: Vec<KeySet>) -> RegionRouteConfig {
    RegionRouteConfig {
        key_get: vec![KeyGet::Header { name: "x-key".into() }],
        hash_key_get: Some(vec![KeyGet::Header { name: "x-hash".into() }]),
        hash_calc: Some(HashCalcConfig {
            algorithm: HashAlgorithm::Crc32,
            modulo: 1000,
            write_back: targets,
        }),
        route_rules: vec![RouteRule::RouteByHashRange],
        // "routing-key" hashes to 554, outside this range.
        cluster_region_ref: install_setting("unused", vec![make_region("unused", 0, 10, "unused:80")]),
        ..Default::default()
    }
}

#[test]
fn prepared_writeback_targets_preserve_labels_and_move_allocation_to_construction() {
    let targets = vec![
        KeySet::Header { name: "x-a".into() },
        KeySet::ResponseHeader { name: "x-b".into() },
        KeySet::Cookie { name: "c".into() },
        KeySet::Ctx { name: "d".into() },
        KeySet::Header { name: "x-a".into() },
    ];
    let config = writeback_config(targets);
    assert_eq!(
        RegionRoute::prepare_writeback_log_targets(&config),
        "hdr:x-a,res_hdr:x-b,cookie:c,ctx:d,hdr:x-a"
    );
    fn prior_label_assembly(config: &RegionRouteConfig) -> String {
        let mut targets = String::new();
        if let Some(calc) = &config.hash_calc {
            for target in &calc.write_back {
                if !targets.is_empty() {
                    targets.push(',');
                }
                targets.push_str(&target.as_log_str());
            }
        }
        targets
    }
    for count in [0, 1, 8, 64] {
        let config = writeback_config(
            (0..count)
                .map(|i| KeySet::Ctx {
                    name: format!("target-{i}-{}", "x".repeat(32)),
                })
                .collect(),
        );
        let (prior, old_hot) = crate::test_allocation_counter::count_allocation_stats(|| prior_label_assembly(&config));
        let (prepared, cold) = crate::test_allocation_counter::count_allocation_stats(|| {
            RegionRoute::prepare_writeback_log_targets(&config)
        });
        let (borrowed, hot) =
            crate::test_allocation_counter::count_allocation_stats(|| std::hint::black_box(prepared.as_str()));
        assert_eq!(hot.calls, 0);
        assert_eq!(borrowed, prepared);
        assert_eq!(prior, prepared);
        assert!(prepared.capacity() <= prior.capacity());
        if count == 0 {
            assert_eq!(cold.calls, 0);
            assert_eq!(prepared.capacity(), 0);
        } else {
            assert!(cold.calls > count);
        }
        println!(
            "targets={count} removed_label_calls={} removed_requested_bytes={} retained_capacity={} inline={}",
            old_hot.calls,
            old_hot.requested_bytes,
            prepared.capacity(),
            std::mem::size_of::<String>()
        );
    }
    let (empty, stats) = crate::test_allocation_counter::count_allocation_stats(|| {
        RegionRoute::prepare_writeback_log_targets(&RegionRouteConfig::default())
    });
    assert!(empty.is_empty());
    assert_eq!(stats.calls, 0);
}

#[tokio::test]
async fn prepared_writeback_logs_keep_generations_modes_failures_and_bypass() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::region_route::plugin::tests",
        "prepared_writeback_logs_keep_generations_modes_failures_and_bypass",
        "EDGION_REGION_WRITEBACK_CHILD",
        "labels",
        || async {
            use edgion_resources::sensitive::SENSITIVE_MODE;
            use std::sync::atomic::Ordering;
            for _bound in [true] {
                for construction_mode in [0, 1, 2] {
                    SENSITIVE_MODE.store(construction_mode, Ordering::SeqCst);
                    let targets = vec![
                        KeySet::Header { name: "x-a".into() },
                        KeySet::ResponseHeader { name: "x-b".into() },
                        KeySet::Cookie { name: "c".into() },
                        KeySet::Ctx { name: "d".into() },
                        KeySet::Header { name: "x-a".into() },
                    ];
                    let mut config = writeback_config(targets.clone());
                    let old = RegionRoute::create(&config, "default");
                    config.hash_calc.as_mut().unwrap().write_back = vec![KeySet::Ctx { name: "new".into() }];
                    let new = RegionRoute::create(&config, "default");
                    drop(config);
                    for mode in [0, 1, 2] {
                        SENSITIVE_MODE.store(mode, Ordering::SeqCst);
                        for (plugin, expected_targets, raw_label) in [
                            (&old, targets.clone(), "hdr:x-a,res_hdr:x-b,cookie:c,ctx:d,hdr:x-a"),
                            (&new, vec![KeySet::Ctx { name: "new".into() }], "ctx:new"),
                        ] {
                            for bypass in [false, true] {
                                let mut session = MockPluginSession::new();
                                setup_header_mocks(
                                    &mut session,
                                    &[
                                        ("x-key", "routing-key"),
                                        ("x-hash", if bypass { "554" } else { "invalid" }),
                                    ],
                                );
                                let mut sequence = mockall::Sequence::new();
                                if bypass {
                                    session.expect_key_set().never();
                                } else {
                                    for (i, expected) in expected_targets.iter().cloned().enumerate() {
                                        session
                                            .expect_key_set()
                                            .withf(move |target, value| {
                                                target.as_log_str() == expected.as_log_str()
                                                    && value.as_deref() == Some("554")
                                            })
                                            .times(1)
                                            .in_sequence(&mut sequence)
                                            .returning(move |_, _| {
                                                if i % 2 == 0 {
                                                    Ok(())
                                                } else {
                                                    Err("fixture failure".into())
                                                }
                                            });
                                    }
                                }
                                let mut log = PluginLog::new("RegionRoute");
                                assert_eq!(
                                    plugin.run_request(&mut session, &mut log).await,
                                    PluginRunningResult::GoodNext
                                );
                                let rendered = log.render_for_test();
                                let lines: Vec<_> = rendered.lines().filter(|line| *line != "--- ").collect();
                                if bypass {
                                    assert_eq!(lines.len(), 1);
                                    assert!(lines[0].starts_with("hash_pass="));
                                } else {
                                    let target = match mode {
                                        0 => raw_label.to_string(),
                                        1 => "***".to_string(),
                                        _ => format!("<E>{raw_label}</E>"),
                                    };
                                    assert_eq!(lines.len(), 3);
                                    assert!(lines[0].starts_with("hash key="));
                                    assert_eq!(lines[1], format!("hash_wb→{target}"));
                                    assert!(lines[2].ends_with("no_range, pass"));
                                }
                            }
                        }
                    }
                }
            }
        },
    )
    .await;
}

fn install_setting(
    local: &str,
    regions: Vec<RegionDef>,
) -> edgion_resources::resources::edgion_config_data::EdgionConfigDataRef {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name = format!("setting-unit-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let resource: EdgionConfigData = serde_json::from_value(serde_json::json!({
        "metadata":{"name":name,"namespace":"default"},
        "spec":{"data":{"type":"ClusterRegionSetting","config":{
            "clusterName":"prod","regionName":local,"regions":regions
        }}}
    }))
    .unwrap();
    get_global_edgion_config_data_store().insert_raw_for_test(format!("default/{name}"), Arc::new(resource));
    serde_json::from_value(serde_json::json!({"name":name})).unwrap()
}

#[tokio::test]
async fn operational_errors_preserve_policy_after_full_compilation() {
    for (fail_open, status) in [(true, 503), (false, 500), (false, 400), (false, 599)] {
        let config = RegionRouteConfig {
            fail_open,
            status_on_error: status,
            cluster_region_ref: serde_json::from_value(serde_json::json!({"name":"absent"})).unwrap(),
            hash_calc: Some(HashCalcConfig {
                modulo: 1,
                algorithm: HashAlgorithm::Crc32,
                write_back: vec![KeySet::Ctx {
                    name: "must-not-write".into(),
                }],
            }),
            route_rules: vec![RouteRule::RouteByHashRange],
            ..Default::default()
        };
        let mut resource = EdgionPlugins::new("policy-test", Default::default());
        resource.metadata.namespace = Some("default".into());
        resource.spec.request_plugins = Some(vec![RequestFilterEntry::new(EdgionPlugin::RegionRoute(config))]);
        let compiled = compile_plugins(&resource);
        assert!(compiled.is_activatable);
        let filter = compiled.plugin_runtime.request_plugins_iter().next().unwrap();
        assert_eq!(filter.name(), "RegionRoute");
        let mut session = MockPluginSession::new();
        session.expect_record_outcome().times(1).return_const(());
        // Any request read/write/jump call is unexpected and fails this mock.
        let result = filter
            .run_request(&mut session, &mut PluginLog::new("RegionRoute"))
            .await;
        assert_eq!(
            result,
            if fail_open {
                PluginRunningResult::GoodNext
            } else {
                PluginRunningResult::ErrResponse { status, body: None }
            }
        );
    }
}

#[tokio::test]
async fn setting_generation_is_atomic_and_unavailable_states_recover() {
    let reference = install_setting("east", vec![make_region("east", 0, 999, "east:80")]);
    let key = format!("default/{}", reference.name);
    let config = RegionRouteConfig {
        cluster_region_ref: reference,
        ..Default::default()
    };
    let plugin = RegionRoute {
        name: "RegionRoute".into(),
        base: Arc::new(config),
        setting_key: Some(key.clone()),
        init_error: None,
        writeback_log_targets: String::new(),
    };
    let store = get_global_edgion_config_data_store();
    let held = plugin.compute_effective_regions().unwrap();
    let original = store.get_region_route_by_key(&key).unwrap().0;
    let mut next = (*original).clone();
    if let ConfigEntry::ClusterRegionSetting(setting) = &mut next.spec.data {
        setting.region_name = "west".into();
        setting.regions[0].name = "west".into();
    }
    store.insert_raw_for_test(&key, Arc::new(next.clone()));
    let current = plugin.compute_effective_regions().unwrap();
    assert_eq!((held.region_name(), held[0].name.as_str()), ("east", "east"));
    assert_eq!((current.region_name(), current[0].name.as_str()), ("west", "west"));
    for mode in ["disabled", "identity", "table", "wrong-type"] {
        let mut broken = next.clone();
        if mode == "disabled" {
            broken.spec.enable = false;
        } else if mode == "wrong-type" {
            broken.spec.data = ConfigEntry::Unsupported;
        } else if let ConfigEntry::ClusterRegionSetting(setting) = &mut broken.spec.data {
            if mode == "identity" {
                setting.region_name = "absent".into();
            } else {
                setting.regions[0].hash_range = [999, 0];
            }
        }
        store.insert_raw_for_test(&key, Arc::new(broken));
        assert!(plugin.compute_effective_regions().is_err(), "{mode}");
        let mut session = MockPluginSession::new();
        session.expect_record_outcome().times(1).return_const(());
        assert_eq!(
            plugin
                .run_request(&mut session, &mut PluginLog::new("RegionRoute"))
                .await,
            PluginRunningResult::GoodNext
        );
        store.insert_raw_for_test(&key, Arc::new(next.clone()));
        assert_eq!(plugin.compute_effective_regions().unwrap().region_name(), "west");
    }
}

#[test]
fn bound_constructor_rejects_structural_errors_but_retains_operational_policy() {
    for (status, target, accepted) in [
        (399, "X-Hash", false),
        (500, "Content-Length", false),
        (500, "X-Hash", true),
    ] {
        let owner: EdgionPlugins = serde_json::from_value(serde_json::json!({
            "metadata":{"name":"cold-constructor","namespace":"default"},
            "spec":{"requestPlugins":[{"type":"RegionRoute","config":{
                "clusterRegionRef":{"name":"setting"},"failOpen":false,"statusOnError":status,
                "hashCalc":{"modulo":1,"writeBack":[{"type":"responseHeader","name":target}]}
            }}]}
        }))
        .unwrap();
        let entry = HttpConfigDataEntry::from_plugins(&owner, 0).unwrap();
        assert_eq!(RegionRoute::create_bound(entry).is_some(), accepted);
    }
}
