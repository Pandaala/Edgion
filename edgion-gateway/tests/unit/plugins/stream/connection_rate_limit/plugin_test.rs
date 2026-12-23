use super::*;
use crate::plugins::stream::stream_plugin_trait::StreamLayer;
use edgion_resources::resources::edgion_stream_plugins::{
    ConnectionRateLimitConfig, PerListenerLimit, PerSourceIpLimit, PerSourceIpMode,
};
use std::net::IpAddr;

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

#[test]
fn remote_buckets_separate_clients_behind_one_peer() {
    let mut ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 9000, StreamLayer::Tcp, 1);
    assert!(ConnectionRateLimitPlugin::selected_ip(&ctx, &IpSource::RemoteIp).is_none());
    for last in [1, 2] {
        ctx.remote_ip = Some(IpAddr::from([192, 0, 2, last]));
        let direct = ConnectionRateLimitPlugin::selected_ip(&ctx, &IpSource::DirectPeerIp).unwrap();
        let remote = ConnectionRateLimitPlugin::selected_ip(&ctx, &IpSource::RemoteIp).unwrap();
        assert_eq!(
            ConnectionRateLimitPlugin::redis_source_key(ctx.listener_port, direct),
            "ip:9000:10.0.0.1"
        );
        assert_eq!(
            ConnectionRateLimitPlugin::redis_source_key(ctx.listener_port, remote),
            format!("ip:9000:192.0.2.{last}")
        );
    }
}

#[tokio::test]
async fn unavailable_redis_does_not_build_dimension_keys() {
    let mut plugin = ConnectionRateLimitPlugin::new(&cfg_local_only(1), "default/lazy-dimension-key/#0");
    for reference in [None, Some("default/lazy-dimension-key-unregistered")] {
        // Missing configuration is a defensive helper branch; on_connection
        // still rejects invalid distributed configurations before this helper.
        plugin.redis_ref = reference.map(str::to_owned);
        for dimension in ["listener", "source_ip"] {
            for failure in [OnRedisFailure::Allow, OnRedisFailure::Deny] {
                let allowed = plugin
                    .redis_dimension(
                        dimension,
                        || panic!("unavailable Redis must not construct a key"),
                        1,
                        1000,
                        &failure,
                    )
                    .await;
                assert_eq!(allowed, matches!(failure, OnRedisFailure::Allow));
            }
        }
    }
}

#[tokio::test]
async fn reload_keeps_local_budget_independent_of_redis_prefix_and_old_parameters() {
    let mut cfg = cfg_local_only(1);
    cfg.per_listener.as_mut().unwrap().interval = "1h".to_string();
    let scope = "default/local-reload-prefix/#0";
    let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 64120, StreamLayer::Stage1, 1);
    let old = ConnectionRateLimitPlugin::new(&cfg, scope);
    assert!(matches!(old.on_connection(&ctx).await, StreamPluginResult::Allow));

    cfg.key_prefix = "different:".to_string();
    let prefix_only = ConnectionRateLimitPlugin::new(&cfg, scope);
    assert_ne!(prefix_only.scoped_key_prefix, old.scoped_key_prefix);
    assert!(matches!(
        prefix_only.on_connection(&ctx).await,
        StreamPluginResult::Deny(_)
    ));

    cfg.per_listener.as_mut().unwrap().rate = 3;
    let raised = ConnectionRateLimitPlugin::new(&cfg, scope);
    assert_eq!(old.pl_rate, Some(1));
    assert_eq!(raised.pl_rate, Some(3));
    assert!(matches!(raised.on_connection(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(old.on_connection(&ctx).await, StreamPluginResult::Allow));
    for plugin in [&prefix_only, &raised, &old, &raised] {
        assert!(matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Deny(_)));
    }
}

#[tokio::test]
async fn redis_denial_does_not_refund_local_token_and_next_attempt_stops_locally() {
    let mut cfg = cfg_local_only(1);
    let listener = cfg.per_listener.as_mut().unwrap();
    listener.interval = "1h".to_string();
    listener.redis_distributed = true;
    cfg.redis_ref = Some("default/local-gate-test-unavailable".to_string());
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/local-before-redis/#0");
    let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 64121, StreamLayer::Stage1, 1);
    assert!(matches!(plugin.on_connection(&ctx).await,
            StreamPluginResult::Deny(reason) if reason == "connrate:deny:listener:redis"));
    assert!(matches!(plugin.on_connection(&ctx).await,
            StreamPluginResult::Deny(reason) if reason == "connrate:deny:listener:local"));
}

#[tokio::test]
async fn redis_source_failure_default_allow_preserves_local_enforcement() {
    let mut cfg = cfg_local_only(1);
    cfg.per_listener.as_mut().unwrap().interval = "1h".to_string();
    cfg.redis_ref = Some("default/local-source-test-unavailable".to_string());
    cfg.per_source_ip = Some(PerSourceIpLimit {
        mode: PerSourceIpMode::Redis,
        ip_source: IpSource::DirectPeerIp,
        rate: 1,
        interval: "1s".to_string(),
        on_redis_failure: OnRedisFailure::Allow,
        interval_duration: None,
    });
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/local-source-failure/#0");
    let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 64122, StreamLayer::Stage1, 1);
    assert!(matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(plugin.on_connection(&ctx).await,
            StreamPluginResult::Deny(reason) if reason == "connrate:deny:listener:local"));
}

#[tokio::test]
async fn exhausted_generation_denies_new_runtime_without_disabling_live_one() {
    let mut cfg = cfg_local_only(2);
    cfg.per_listener.as_mut().unwrap().interval = "1h".to_string();
    let scope = "default/local-generation-exhaustion/#0";
    let old = ConnectionRateLimitPlugin::new(&cfg, scope);
    old.local_gate.as_ref().unwrap().exhaust_generations_for_test();
    let exhausted = ConnectionRateLimitPlugin::new(&cfg, scope);
    assert!(exhausted.init_failed);
    assert!(exhausted.local_gate.is_none());
    let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 64123, StreamLayer::Stage1, 1);
    assert!(matches!(exhausted.on_connection(&ctx).await,
            StreamPluginResult::Deny(reason) if reason == "connrate:deny:invalid-config"));
    assert!(matches!(old.on_connection(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(old.on_connection(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(old.on_connection(&ctx).await, StreamPluginResult::Deny(_)));
}

#[test]
fn redis_timeout_is_parsed_from_config() {
    let mut cfg = cfg_local_only(10);
    cfg.redis_timeout = "750ms".to_string();
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/test-esp/#0");
    assert_eq!(plugin.redis_timeout, std::time::Duration::from_millis(750));
}

#[test]
fn redis_timeout_is_clamped_to_cap() {
    let mut cfg = cfg_local_only(10);
    cfg.redis_timeout = "30s".to_string();
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/test-esp/#0");
    assert_eq!(plugin.redis_timeout, std::time::Duration::from_millis(1000));
}

#[tokio::test]
async fn local_gate_denies_over_rate() {
    // Use a unique port so the global registry slot is isolated from other tests.
    let port = 64111u16;
    let plugin = ConnectionRateLimitPlugin::new(&cfg_local_only(2), "default/test-esp/#0");
    let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), port, StreamLayer::Stage1, 1);
    let mut admitted = 0;
    for _ in 0..5 {
        if matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Allow) {
            admitted += 1;
        }
    }
    // capacity 2 in a 1s window, all within the same test instant
    assert!(admitted <= 2, "expected <=2 admits, got {admitted}");
}

#[tokio::test]
async fn invalid_config_without_dimension_denies_before_runtime_work() {
    let mut cfg = cfg_local_only(1);
    cfg.per_listener = None;
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/invalid-empty/#0");
    let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 64112, StreamLayer::Stage1, 1);

    assert!(matches!(
        plugin.on_connection(&ctx).await,
        StreamPluginResult::Deny(reason) if reason == "connrate:deny:invalid-config"
    ));
}

fn source_config(mode: PerSourceIpMode) -> ConnectionRateLimitConfig {
    let mut cfg = cfg_local_only(1);
    cfg.per_listener = None;
    cfg.per_source_ip = Some(PerSourceIpLimit {
        mode,
        ip_source: IpSource::DirectPeerIp,
        rate: 1,
        interval: "1h".into(),
        on_redis_failure: OnRedisFailure::Deny,
        interval_duration: None,
    });
    cfg
}

#[tokio::test]
async fn local_sources_fold_mapped_addresses_and_survive_redis_mode_changes() {
    let mut cfg = source_config(PerSourceIpMode::Local);
    let scope = "default/local-ip-reload/#0";
    let local = ConnectionRateLimitPlugin::new(&cfg, scope);
    let mut ctx = StreamContext::new(IpAddr::from([192, 0, 2, 1]), 80, StreamLayer::Stage1, 1);
    assert!(matches!(local.on_connection(&ctx).await, StreamPluginResult::Allow));
    ctx.direct_peer_ip = "::ffff:192.0.2.1".parse().unwrap();
    assert!(
        matches!(local.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local")
    );

    cfg.key_prefix = "updated:".into();
    cfg.redis_ref = Some("default/local-ip-absent".into());
    cfg.per_source_ip.as_mut().unwrap().mode = PerSourceIpMode::Redis;
    let redis = ConnectionRateLimitPlugin::new(&cfg, scope);
    assert!(
        matches!(redis.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:redis")
    );
    cfg.per_source_ip.as_mut().unwrap().mode = PerSourceIpMode::LocalAndRedis;
    let both = ConnectionRateLimitPlugin::new(&cfg, scope);
    assert!(
        matches!(both.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local")
    );
    ctx.direct_peer_ip = IpAddr::from([192, 0, 2, 2]);
    assert!(
        matches!(both.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:redis")
    );
    assert!(
        matches!(local.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local")
    );
}

#[tokio::test]
async fn local_remote_ip_requires_identity_and_separates_clients() {
    let mut cfg = source_config(PerSourceIpMode::Local);
    cfg.per_source_ip.as_mut().unwrap().ip_source = IpSource::RemoteIp;
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/local-ip-remote/#0");
    assert!(plugin.requires_remote_ip());
    let mut ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 9000, StreamLayer::Tcp, 1);
    assert!(
        matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "stream:remote_ip_unavailable")
    );
    for last in [1, 2] {
        ctx.remote_ip = Some(IpAddr::from([192, 0, 2, last]));
        assert!(matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Allow));
        assert!(
            matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local")
        );
    }
}

#[tokio::test]
async fn pinned_views_keep_their_local_dimensions_and_ip_selector() {
    let scope = "default/local-ip-pinned-view/#0";
    let mut cfg = cfg_local_only(4);
    cfg.per_listener.as_mut().unwrap().interval = "1h".into();
    let listener_only = ConnectionRateLimitPlugin::new(&cfg, scope);
    cfg.per_source_ip = source_config(PerSourceIpMode::Local).per_source_ip;
    let direct = ConnectionRateLimitPlugin::new(&cfg, scope);
    cfg.per_source_ip.as_mut().unwrap().ip_source = IpSource::RemoteIp;
    let remote = ConnectionRateLimitPlugin::new(&cfg, scope);

    let mut ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 80, StreamLayer::Tcp, 1);
    ctx.remote_ip = Some(IpAddr::from([192, 0, 2, 1]));
    assert!(matches!(remote.on_connection(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(direct.on_connection(&ctx).await, StreamPluginResult::Allow));
    assert!(matches!(direct.on_connection(&ctx).await,
        StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local"));
    assert!(matches!(
        listener_only.on_connection(&ctx).await,
        StreamPluginResult::Allow
    ));
    assert!(matches!(remote.on_connection(&ctx).await,
        StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local"));
}

#[tokio::test]
async fn source_rejection_precedes_both_redis_dimensions() {
    let mut cfg = source_config(PerSourceIpMode::LocalAndRedis);
    cfg.redis_ref = Some("default/local-both-absent".into());
    cfg.per_listener = cfg_local_only(2).per_listener;
    let listener = cfg.per_listener.as_mut().unwrap();
    listener.interval = "1h".into();
    listener.redis_distributed = true;
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/local-both-redis/#0");
    let mut ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 443, StreamLayer::Stage1, 1);
    assert!(
        matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:listener:redis")
    );
    assert!(
        matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local")
    );
    ctx.direct_peer_ip = IpAddr::from([10, 0, 0, 2]);
    assert!(
        matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:listener:redis")
    );
}

#[tokio::test(start_paused = true)]
async fn redis_timeouts_obey_failure_policy_and_unavailability_cannot_bypass_local_limits() {
    for failure in [OnRedisFailure::Allow, OnRedisFailure::Deny] {
        let mut cfg = source_config(PerSourceIpMode::LocalAndRedis);
        cfg.redis_ref = Some("default/local-ip-timeout-absent".into());
        cfg.per_source_ip.as_mut().unwrap().on_redis_failure = failure.clone();
        let allow = matches!(failure, OnRedisFailure::Allow);
        let plugin = ConnectionRateLimitPlugin::new(&cfg, &format!("default/local-ip-timeout-{allow}/#0"));
        let start = tokio::time::Instant::now();
        assert_eq!(
            plugin.redis_result("source_ip", &failure, std::future::pending()).await,
            allow
        );
        assert_eq!(start.elapsed(), Duration::from_millis(100));
        let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 80, StreamLayer::Stage1, 1);
        assert_eq!(
            matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Allow),
            allow
        );
        assert!(
            matches!(plugin.on_connection(&ctx).await, StreamPluginResult::Deny(reason) if reason == "connrate:deny:source_ip:local")
        );
    }
}

#[tokio::test]
async fn missing_redis_ref_denies_even_when_failure_policy_defaults_allow() {
    let mut cfg = cfg_local_only(1);
    cfg.per_listener = None;
    cfg.per_source_ip = Some(PerSourceIpLimit {
        mode: PerSourceIpMode::Redis,
        ip_source: IpSource::DirectPeerIp,
        rate: 1,
        interval: "1s".to_string(),
        on_redis_failure: OnRedisFailure::Allow,
        interval_duration: None,
    });
    let plugin = ConnectionRateLimitPlugin::new(&cfg, "default/invalid-redis/#0");
    let ctx = StreamContext::new(IpAddr::from([10, 0, 0, 1]), 64113, StreamLayer::Stage1, 1);

    assert!(matches!(
        plugin.on_connection(&ctx).await,
        StreamPluginResult::Deny(reason) if reason == "connrate:deny:invalid-config"
    ));
}
