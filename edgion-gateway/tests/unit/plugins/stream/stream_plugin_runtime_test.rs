use super::*;
use crate::plugins::stream::stream_plugin_trait::StreamLayer;
use edgion_resources::resources::edgion_plugins::plugin_configs::{
    DefaultAction, GeoIpLocationConfig, GeoRule, GeoRuleGroup, GeoRuleKey, GeoRuleSource,
};
use edgion_resources::resources::edgion_plugins::{OnRedisFailure, RateLimitAlgorithm};
use edgion_resources::resources::edgion_stream_plugins::{
    ConnectionIpRestrictionRules, ConnectionRateLimitConfig, GlobalConnectionIpRestrictionConfig, PerListenerLimit,
};
use edgion_resources::resources::plugin_policy::{PluginPolicyConfig, PolicyActionKind};
use std::collections::HashMap;
use std::net::IpAddr;

fn policy_runtime(entries: &[StreamPluginEntry], key: &str, action: PolicyActionKind) -> StreamPluginRuntime {
    let mut policy = PluginPolicyConfig::default();
    policy
        .deny
        .push(edgion_resources::resources::plugin_policy::PluginPolicyEntryConfig {
            name: "stream/ConnectionRateLimit".to_string(),
            action: Some(action),
            block_status: None,
        });
    let policy = policy.compile().unwrap();
    StreamPluginRuntime::from_cached_entries(entries, "default", key, Some(&policy), &mut vec![None; entries.len()])
}

fn cfg_local_only(rate: u64) -> ConnectionRateLimitConfig {
    ConnectionRateLimitConfig {
        redis_ref: None,
        algorithm: RateLimitAlgorithm::SlidingWindow,
        key_prefix: "edgion:crl:".to_string(),
        per_listener: Some(PerListenerLimit {
            rate,
            interval: "1s".to_string(),
            redis_distributed: false,
            on_redis_failure: OnRedisFailure::Deny,
            interval_duration: None,
        }),
        per_source_ip: None,
        redis_timeout: "100ms".to_string(),
    }
}

fn valid_geoip_config() -> GeoIpLocationConfig {
    GeoIpLocationConfig {
        fail_open: Some(false),
        default_action: DefaultAction::Allow,
        deny_rule_groups: vec![GeoRuleGroup {
            invalid_input: false,
            name: None,
            rules: vec![GeoRule {
                source: GeoRuleSource::DirectPeerIp,
                key: GeoRuleKey::Cidr,
                values: Vec::new(),
                cidr: serde_json::from_value(serde_json::json!({"ipRefs":[{"name":"networks"}]})).unwrap(),
            }],
        }],
        ..Default::default()
    }
}

fn entry(plugin: EdgionStreamPlugin) -> StreamPluginEntry {
    StreamPluginEntry { enable: true, plugin }
}

#[tokio::test]
async fn blocked_bypassed_disabled_and_invalid_chains_cannot_activate_new_budgets() {
    for mode in ["block", "bypass", "disabled", "invalid"] {
        let key = format!("default/local-gate-inert-{mode}");
        let mut cfg = cfg_local_only(1);
        cfg.per_listener.as_mut().unwrap().interval = "1h".to_string();
        let old = StreamPluginRuntime::from_stream_plugins(
            &[entry(EdgionStreamPlugin::ConnectionRateLimit(cfg.clone()))],
            "default",
            &key,
        );
        let ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 18090, StreamLayer::Stage1, 1);
        assert!(matches!(old.run(&ctx).await, StreamPluginResult::Allow));
        cfg.per_listener.as_mut().unwrap().rate = 100;
        let mut candidate = entry(EdgionStreamPlugin::ConnectionRateLimit(cfg.clone()));
        if mode == "disabled" {
            candidate.enable = false;
        }
        let mut entries = vec![candidate];
        if mode == "invalid" {
            cfg.per_listener.as_mut().unwrap().rate = 0;
            entries.push(entry(EdgionStreamPlugin::ConnectionRateLimit(cfg)));
        }
        let next = match mode {
            "block" => policy_runtime(&entries, &key, PolicyActionKind::Block),
            "bypass" => policy_runtime(&entries, &key, PolicyActionKind::Bypass),
            _ => StreamPluginRuntime::from_stream_plugins(&entries, "default", &key),
        };
        let outcome = next.run(&ctx).await;
        if matches!(mode, "block" | "invalid") {
            assert!(matches!(outcome, StreamPluginResult::Deny(_)));
        } else {
            assert!(matches!(outcome, StreamPluginResult::Allow));
        }
        assert!(
            matches!(old.run(&ctx).await, StreamPluginResult::Deny(_)),
            "{mode} activated a budget"
        );
    }
}

#[tokio::test]
async fn repeated_listener_route_attachment_consumes_twice_and_other_entries_are_independent() {
    let mut cfg = cfg_local_only(2);
    cfg.per_listener.as_mut().unwrap().interval = "1h".to_string();
    let key = "default/local-gate-layered-runtime";
    let one = entry(EdgionStreamPlugin::ConnectionRateLimit(cfg.clone()));
    let runtime = StreamPluginRuntime::from_stream_plugins(std::slice::from_ref(&one), "default", key);
    let listener = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 18091, StreamLayer::Stage1, 1);
    let route = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 18091, StreamLayer::Tcp, 1);
    assert!(matches!(runtime.run(&listener).await, StreamPluginResult::Allow));
    assert!(matches!(runtime.run(&route).await, StreamPluginResult::Allow));
    assert!(matches!(runtime.run(&listener).await, StreamPluginResult::Deny(_)));

    let other = StreamPluginRuntime::from_stream_plugins(
        std::slice::from_ref(&one),
        "default",
        "default/local-gate-other-runtime",
    );
    assert!(matches!(other.run(&listener).await, StreamPluginResult::Allow));
    // Disabled index 0 is inert; index 1 has its own untouched budget.
    let mut disabled = one.clone();
    disabled.enable = false;
    let second_entry = StreamPluginRuntime::from_stream_plugins(&[disabled, one], "default", key);
    assert!(matches!(second_entry.run(&listener).await, StreamPluginResult::Allow));
    assert!(matches!(second_entry.run(&listener).await, StreamPluginResult::Allow));
    assert!(matches!(second_entry.run(&listener).await, StreamPluginResult::Deny(_)));
}

#[tokio::test]
async fn missing_remote_identity_denies_before_consuming_listener_quota() {
    let mut cfg = cfg_local_only(1);
    cfg.per_listener.as_mut().unwrap().interval = "1h".to_string();
    let acl = serde_json::from_value(serde_json::json!({
        "ipSource":"RemoteIp", "denyRefs":[{"name":"absent"}]
    }))
    .unwrap();
    let runtime = StreamPluginRuntime::from_stream_plugins(
        &[
            entry(EdgionStreamPlugin::ConnectionRateLimit(cfg)),
            entry(EdgionStreamPlugin::IpRestriction(acl)),
        ],
        "remote-preflight",
        "remote-preflight/filter",
    );
    let mut ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 18092, StreamLayer::Stage1, 1);
    for layer in [StreamLayer::Stage1, StreamLayer::Tcp] {
        ctx.layer = layer;
        assert!(matches!(
            runtime.run(&ctx).await,
            StreamPluginResult::Deny(Cow::Borrowed("stream:remote_ip_unavailable"))
        ));
    }
    ctx.remote_ip = Some(IpAddr::from([192, 0, 2, 1]));
    assert!(matches!(runtime.run(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(runtime.run(&ctx).await, StreamPluginResult::Deny(_)));
}

async fn assert_invalid_gate_precedes_rate_limit(
    invalid_plugin: EdgionStreamPlugin,
    expected_reason: &str,
    resource_key: &str,
) {
    let mut one_token = cfg_local_only(1);
    one_token
        .per_listener
        .as_mut()
        .expect("test config must contain a per-listener limit")
        .interval = "1h".to_string();
    let entries = [
        entry(EdgionStreamPlugin::ConnectionRateLimit(one_token.clone())),
        entry(invalid_plugin),
    ];
    let runtime = StreamPluginRuntime::from_stream_plugins(&entries, "default", resource_key);
    let ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 18080, StreamLayer::Stage1, 1);
    assert!(matches!(
        runtime.run(&ctx).await,
        StreamPluginResult::Deny(reason) if reason == expected_reason
    ));

    // Reuse the same resource/index identity. If the earlier valid plugin had
    // run before the invalid-config gate, its only token would already be gone.
    let valid_only = StreamPluginRuntime::from_stream_plugins(
        &[entry(EdgionStreamPlugin::ConnectionRateLimit(one_token))],
        "default",
        resource_key,
    );
    assert!(matches!(valid_only.run(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(valid_only.run(&ctx).await, StreamPluginResult::Deny(_)));
}

#[tokio::test]
async fn block_policy_denies_connection_bypass_policy_skips() {
    let blocked = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::ConnectionRateLimit(cfg_local_only(10)),
    };
    let runtime = policy_runtime(&[blocked], "default/test-esp", PolicyActionKind::Block);
    let ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 8080, StreamLayer::Stage1, 1);
    match runtime.run(&ctx).await {
        StreamPluginResult::Deny(Cow::Owned(reason)) => {
            assert_eq!(reason, "plugin disabled by policy: stream/ConnectionRateLimit")
        }
        other => panic!("expected Deny, got {other:?}"),
    }

    let bypassed = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::ConnectionRateLimit(cfg_local_only(10)),
    };
    let runtime = policy_runtime(&[bypassed], "default/test-esp", PolicyActionKind::Bypass);
    assert!(runtime.is_empty(), "bypassed plugin must not be instantiated");
}

#[tokio::test]
async fn block_policy_dominates_regardless_of_entry_position() {
    // A restricted entry after a normal plugin must still gate first.
    let normal = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::GeoIpLocation(valid_geoip_config()),
    };
    let blocked = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::ConnectionRateLimit(cfg_local_only(10)),
    };
    let runtime = policy_runtime(&[normal, blocked], "default/test-esp", PolicyActionKind::Block);
    let ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 8081, StreamLayer::Stage1, 1);
    match runtime.run(&ctx).await {
        StreamPluginResult::Deny(reason) => {
            assert!(reason.contains("plugin disabled by policy: stream/ConnectionRateLimit"))
        }
        other => panic!("expected Deny, got {other:?}"),
    }
}

#[tokio::test]
async fn invalid_ip_restriction_is_a_front_gate_without_state_consumption() {
    assert_invalid_gate_precedes_rate_limit(
        EdgionStreamPlugin::IpRestriction(ConnectionIpRestrictionRules::default()),
        "invalid stream/IpRestriction configuration",
        "default/invalid-ip-restriction-front-gate",
    )
    .await;
}

#[tokio::test]
async fn inline_acl_is_a_front_gate_without_state_consumption() {
    let rules: ConnectionIpRestrictionRules = serde_json::from_str(
        r#"{
                "allowRefs": [{"name": "office"}],
                "allow": [],
                "invalidInput": false,
                "message": "legacy response text"
            }"#,
    )
    .expect("inline input must deserialize as typed invalidity");
    assert_invalid_gate_precedes_rate_limit(
        EdgionStreamPlugin::IpRestriction(rules),
        "invalid stream/IpRestriction configuration",
        "default/inline-acl-front-gate",
    )
    .await;
}

#[tokio::test]
async fn invalid_connection_rate_limit_is_a_front_gate_without_state_consumption() {
    let mut invalid = cfg_local_only(1);
    invalid.per_listener = None;
    assert_invalid_gate_precedes_rate_limit(
        EdgionStreamPlugin::ConnectionRateLimit(invalid),
        "invalid stream/ConnectionRateLimit configuration",
        "default/invalid-connection-rate-limit-front-gate",
    )
    .await;
}

#[tokio::test]
async fn invalid_disabled_inner_gcir_is_a_front_gate_without_state_consumption() {
    let invalid = GlobalConnectionIpRestrictionConfig {
        ip_source: edgion_resources::resources::edgion_plugins::IpSource::DirectPeerIp,
        enable: false,
        active_profile: "missing".to_string(),
        profiles: HashMap::new(),
        description: None,
        active_profile_ref: None,
    };
    assert_invalid_gate_precedes_rate_limit(
        EdgionStreamPlugin::GlobalConnectionIpRestriction(invalid),
        "invalid stream/GlobalConnectionIpRestriction configuration",
        "default/invalid-gcir-front-gate",
    )
    .await;
}

#[tokio::test]
async fn disabled_and_policy_bypassed_invalid_entries_remain_inert() {
    let disabled = StreamPluginEntry {
        enable: false,
        plugin: EdgionStreamPlugin::IpRestriction(ConnectionIpRestrictionRules::default()),
    };
    let mut invalid_rate = cfg_local_only(1);
    invalid_rate.per_listener = None;
    let bypassed = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::ConnectionRateLimit(invalid_rate),
    };

    let runtime = policy_runtime(
        &[disabled, bypassed],
        "default/inert-invalid-entries",
        PolicyActionKind::Bypass,
    );
    assert!(runtime.is_empty());
}

#[tokio::test]
async fn invalid_geoip_config_installs_an_always_deny_gate() {
    let invalid = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::GeoIpLocation(GeoIpLocationConfig::default()),
    };
    let runtime = StreamPluginRuntime::from_stream_plugins(&[invalid], "default", "default/test-esp");
    assert!(!runtime.is_empty());

    let ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 8080, StreamLayer::Stage1, 1);
    assert!(matches!(
        runtime.run(&ctx).await,
        StreamPluginResult::Deny(Cow::Borrowed("invalid stream/GeoIpLocation configuration"))
    ));
}

#[tokio::test]
async fn invalid_geoip_config_cannot_be_undone_and_policy_block_stays_first() {
    let geo_entries = || {
        [
            StreamPluginEntry {
                enable: true,
                plugin: EdgionStreamPlugin::GeoIpLocation(GeoIpLocationConfig::default()),
            },
            StreamPluginEntry {
                enable: true,
                plugin: EdgionStreamPlugin::GeoIpLocation(valid_geoip_config()),
            },
        ]
    };
    let ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 8080, StreamLayer::Stage1, 1);

    let runtime = StreamPluginRuntime::from_stream_plugins(&geo_entries(), "default", "default/test-esp");
    assert!(matches!(
        runtime.run(&ctx).await,
        StreamPluginResult::Deny(Cow::Borrowed("invalid stream/GeoIpLocation configuration"))
    ));

    let blocked = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::ConnectionRateLimit(cfg_local_only(10)),
    };
    let mut entries = geo_entries().to_vec();
    entries.push(blocked);
    let runtime = policy_runtime(&entries, "default/test-esp", PolicyActionKind::Block);

    assert!(matches!(
        runtime.run(&ctx).await,
        StreamPluginResult::Deny(reason)
            if reason == "plugin disabled by policy: stream/ConnectionRateLimit"
    ));
}

#[tokio::test]
async fn standalone_entries_are_allowed() {
    let entry = StreamPluginEntry {
        enable: true,
        plugin: EdgionStreamPlugin::ConnectionRateLimit(cfg_local_only(1_000_000)),
    };
    let runtime = StreamPluginRuntime::from_stream_plugins(&[entry], "default", "default/test-esp");
    assert!(!runtime.is_empty());
    let ctx = StreamContext::new(IpAddr::from([127, 0, 0, 1]), 8082, StreamLayer::Stage1, 1);
    assert!(matches!(runtime.run(&ctx).await, StreamPluginResult::Allow));
}

#[tokio::test]
async fn unsupported_direct_stream_entries_deny_before_disable_and_policy_checks() {
    let policy = PluginPolicyConfig {
        allow: Some(Vec::new()),
        denied_action: PolicyActionKind::Bypass,
        ..Default::default()
    }
    .compile()
    .unwrap();
    let ctx = StreamContext::new("127.0.0.1".parse().unwrap(), 443, StreamLayer::Stage1, 1);
    assert!(matches!(
        StreamPluginRuntime::unsupported_source().run(&ctx).await,
        StreamPluginResult::Deny(Cow::Borrowed("unsupported stream plugin type"))
    ));
    for enabled in [true, false] {
        let entry: StreamPluginEntry = serde_json::from_value(serde_json::json!({
            "type":"FuturePlugin", "enable":enabled, "config":{}
        }))
        .unwrap();
        let mut cache = vec![None];
        let runtime =
            StreamPluginRuntime::from_cached_entries(&[entry], "default", "default/unknown", Some(&policy), &mut cache);
        assert!(matches!(
            runtime.run(&ctx).await,
            StreamPluginResult::Deny(Cow::Borrowed("unsupported stream plugin type"))
        ));
        assert!(cache[0].is_none());
    }
}

use edgion_resources::refs::ip_list_fields::PreparedIpListReferences;
impl StreamPluginRuntime {
    pub(crate) fn from_stream_plugins(entries: &[StreamPluginEntry], namespace: &str, resource_key: &str) -> Self {
        Self::from_cached_entries(entries, namespace, resource_key, None, &mut vec![None; entries.len()])
    }
    pub(crate) fn from_cached_entries(
        entries: &[StreamPluginEntry],
        namespace: &str,
        resource_key: &str,
        policy: Option<&CompiledPluginPolicy>,
        cache: &mut [Option<StreamEntryOutcome>],
    ) -> Self {
        let owner: edgion_resources::EdgionStreamPlugins = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "fixture", "namespace": namespace}, "spec": {"plugins": entries}
        }))
        .unwrap();
        let prepared = PreparedIpListReferences::from_stream_plugins(&owner);
        let binding = prepared.bind_stream_plugins(&owner).unwrap();
        Self::from_owner_cached(&binding, resource_key, policy, cache)
    }
}

fn active_redis_owner(per_source: bool) -> edgion_resources::EdgionStreamPlugins {
    let dimension = if per_source { "perSourceIp" } else { "perListener" };
    let mut limit = serde_json::json!({"rate":1000,"interval":"1s","onRedisFailure":"Allow"});
    if !per_source {
        limit["redisDistributed"] = serde_json::json!(true);
    }
    serde_json::from_value(serde_json::json!({
        "metadata":{"name":"redis-owner","namespace":"r6h"},"spec":{"plugins":[{
            "type":"ConnectionRateLimit","config":{"redisRef":"r6h/unregistered",dimension:limit}
        }]}
    }))
    .unwrap()
}

fn actual_redis_runtime(
    owner: &edgion_resources::EdgionStreamPlugins,
    policy: Option<&CompiledPluginPolicy>,
    cache: &mut [Option<StreamEntryOutcome>],
) -> StreamPluginRuntime {
    let prepared = PreparedIpListReferences::from_stream_plugins(owner);
    let binding = prepared.bind_stream_plugins(owner).unwrap();
    StreamPluginRuntime::from_owner_cached(&binding, "r6h/valid-looking-key", policy, cache)
}

struct CountedPassingStreamPlugin(Arc<std::sync::atomic::AtomicUsize>);
#[async_trait::async_trait]
impl StreamPlugin for CountedPassingStreamPlugin {
    fn name(&self) -> &str {
        "CountedPassingStreamPlugin"
    }
    async fn on_connection(&self, _ctx: &StreamContext) -> StreamPluginResult {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        StreamPluginResult::Allow
    }
}

#[tokio::test]
async fn stream_redis_requires_current_grant_even_with_cached_allow() {
    use edgion_resources::refs::link_sys_grants::LinkSysConsumer;
    let mut owner = active_redis_owner(false);
    owner.metadata.namespace = Some("apps".into());
    let mut cache = vec![None];
    let context = StreamContext::new("127.0.0.1".parse().unwrap(), 21982, StreamLayer::Stage1, 1);
    for permitted in [true, false, true] {
        owner.bind_link_sys_grants(|_| permitted);
        let runtime = actual_redis_runtime(&owner, None, &mut cache);
        assert_eq!(
            matches!(runtime.run(&context).await, StreamPluginResult::Allow),
            permitted
        );
    }
}

#[tokio::test]
async fn active_redis_owner_gate_precedes_allow_failure_policy_and_cached_execution() {
    let context = StreamContext::new("127.0.0.1".parse().unwrap(), 21981, StreamLayer::Stage1, 1);
    for per_source in [false, true] {
        let valid = active_redis_owner(per_source);
        let mut cache = vec![None];
        let runtime = actual_redis_runtime(&valid, None, &mut cache);
        assert!(cache[0].is_some());
        assert!(matches!(runtime.run(&context).await, StreamPluginResult::Allow));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let decoy: Arc<dyn StreamPlugin> = Arc::new(CountedPassingStreamPlugin(calls.clone()));
        cache[0] = Some(Ok(decoy.clone()));
        assert!(matches!(
            actual_redis_runtime(&valid, None, &mut cache).run(&context).await,
            StreamPluginResult::Allow
        ));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        for bad_namespace in [None, Some(""), Some("bad/ns")] {
            let mut invalid = valid.clone();
            if let Some(namespace) = bad_namespace {
                invalid.metadata.namespace = Some(namespace.into());
            } else {
                invalid.metadata.name = None;
            }
            let mut empty = vec![None];
            let runtime = actual_redis_runtime(&invalid, None, &mut empty);
            assert!(empty[0].is_none());
            assert!(matches!(
                runtime.run(&context).await,
                StreamPluginResult::Deny(Cow::Borrowed("invalid owning LinkSys reference"))
            ));
            let runtime = actual_redis_runtime(&invalid, None, &mut cache);
            assert!(matches!(
                runtime.run(&context).await,
                StreamPluginResult::Deny(Cow::Borrowed("invalid owning LinkSys reference"))
            ));
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "invalid owner must not execute cached passing entry"
            );
        }
    }
}

#[tokio::test]
async fn stream_redis_owner_gate_respects_local_activity_and_policy_precedence() {
    let context = StreamContext::new("127.0.0.1".parse().unwrap(), 21982, StreamLayer::Stage1, 1);
    let mut owner = active_redis_owner(false);
    owner.metadata.name = None;
    let EdgionStreamPlugin::ConnectionRateLimit(config) = &mut owner.spec.plugins.as_mut().unwrap()[0].plugin else {
        unreachable!()
    };
    config.per_listener.as_mut().unwrap().redis_distributed = false;
    config.redis_ref = Some("inactive/bad/key".into());
    assert!(matches!(
        actual_redis_runtime(&owner, None, &mut [None]).run(&context).await,
        StreamPluginResult::Allow
    ));
    let mut owner = active_redis_owner(true);
    owner.metadata.name = None;
    for action in ["bypass", "block"] {
        let policy: PluginPolicyConfig =
            serde_json::from_value(serde_json::json!({"deny":[{"name":"stream/ConnectionRateLimit","action":action}]}))
                .unwrap();
        let policy = policy.compile().unwrap();
        let mut cache = vec![None];
        let runtime = actual_redis_runtime(&owner, Some(&policy), &mut cache);
        assert!(cache[0].is_none());
        if action == "bypass" {
            assert!(runtime.is_empty());
        } else {
            assert!(
                matches!(runtime.run(&context).await,StreamPluginResult::Deny(reason) if reason == "plugin disabled by policy: stream/ConnectionRateLimit")
            );
        }
    }
    owner.spec.plugins.as_mut().unwrap()[0].enable = false;
    let mut cache = vec![None];
    assert!(actual_redis_runtime(&owner, None, &mut cache).is_empty());
    assert!(cache[0].is_none());
    let mut owner = active_redis_owner(true);
    let EdgionStreamPlugin::ConnectionRateLimit(config) = &mut owner.spec.plugins.as_mut().unwrap()[0].plugin else {
        unreachable!()
    };
    config.redis_ref = Some("bad/target/key".into());
    assert!(
        matches!(actual_redis_runtime(&owner,None,&mut [None]).run(&context).await,StreamPluginResult::Deny(reason) if reason == "invalid stream/ConnectionRateLimit configuration")
    );
}
