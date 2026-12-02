use super::*;

fn passive(threshold: u32, max_percent: u32) -> PassiveHealthCheck {
    let mut passive: PassiveHealthCheck = serde_json::from_str("{}").unwrap();
    passive.unhealthy_threshold = threshold;
    passive.max_ejection_percent = max_percent;
    passive
}

fn active(healthy: u32, unhealthy: u32) -> ActiveHealthCheck {
    ActiveHealthCheck {
        path: Some("/healthz".to_string()),
        interval_sec: 10,
        timeout_ms: 2_000,
        healthy_threshold: healthy,
        unhealthy_threshold: unhealthy,
    }
}

fn addr(last: u8) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, last], 8080))
}

fn pool(addrs: &[SocketAddr], passive: Option<&PassiveHealthCheck>) -> Arc<OutboundHealth> {
    OutboundHealth::with_endpoints_for_test(addrs, passive)
}

fn dest_for(health: &OutboundHealth, target: SocketAddr) -> Arc<DestHealth> {
    health
        .current()
        .dests
        .iter()
        .find(|dest| dest.addr == Some(target))
        .cloned()
        .unwrap()
}

/// Fail one specific endpoint until its passive threshold is reached.
fn fail_endpoint(health: &OutboundHealth, target: SocketAddr, times: u32) {
    let dest = dest_for(health, target);
    for _ in 0..times {
        assert!(dest.is_usable());
        health.record(&dest, AttemptOutcome::Failure);
    }
}

#[test]
fn passive_expiry_restores_concurrent_admission_and_starts_a_new_streak() {
    let health = OutboundHealth::new(HealthTarget::Static("http://10.0.0.1:80".into()), Some(&passive(2, 50)));
    for _ in 0..2 {
        let dest = health.pick(&[]).unwrap();
        health.record(&dest, AttemptOutcome::Failure);
    }
    assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));

    health.pool.state.expire_deadlines_for_test();
    let first = health.pick(&[]).unwrap();
    let second = health
        .pick(&[])
        .expect("expiry permits another call before the first completes");
    health.record(&first, AttemptOutcome::Failure);
    assert!(health.pick(&[]).is_ok(), "a new failure streak starts at zero");
    health.record(&second, AttemptOutcome::Failure);
    assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));
    assert_eq!(health.pool.state.num_ejections(), 2);
}

#[test]
fn expiry_leaves_an_actively_unhealthy_destination_unavailable() {
    let health = OutboundHealth::new(HealthTarget::Static("http://10.0.0.1:80".into()), Some(&passive(1, 50)));
    let dest = health.pick(&[]).unwrap();
    let check = active(2, 1);
    health.record(&dest, AttemptOutcome::Failure);
    health.record_active(&dest, &check, false);
    health.pool.state.expire_deadlines_for_test();
    health.record_active(&dest, &check, true);
    assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));
    health.record_active(&dest, &check, true);
    assert!(health.pick(&[]).is_ok());
}

#[test]
fn late_success_after_active_recovery_preserves_a_new_ejection() {
    let health = OutboundHealth::new(HealthTarget::Static("http://10.0.0.1:80".into()), Some(&passive(1, 50)));
    let late = health.pick(&[]).unwrap();
    health.record(&health.pick(&[]).unwrap(), AttemptOutcome::Failure);
    health.record_active(&late, &active(1, 1), true);
    health.record(&health.pick(&[]).unwrap(), AttemptOutcome::Failure);
    health.record(&late, AttemptOutcome::Success);
    assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));
}

#[test]
fn untouched_expired_destination_releases_pool_ejection_capacity() {
    let health = pool(&[addr(1), addr(2)], Some(&passive(1, 50)));
    let first = dest_for(&health, addr(1));
    let second = dest_for(&health, addr(2));
    fail_endpoint(&health, addr(1), 1);
    health.record(&second, AttemptOutcome::Failure);
    assert!(second.is_usable(), "the active deadline consumes the only slot");
    first.state.expire_deadlines_for_test();
    health.record(&second, AttemptOutcome::Failure);
    assert!(!second.is_usable(), "an expired deadline cannot consume a slot");
    assert!(first.is_usable());
}

#[test]
fn success_resets_the_consecutive_counter() {
    let health = OutboundHealth::new(HealthTarget::Static("http://10.0.0.1:80".into()), Some(&passive(2, 50)));
    for outcome in [
        AttemptOutcome::Failure,
        AttemptOutcome::Success,
        AttemptOutcome::Failure,
    ] {
        let pick = health.pick(&[]).unwrap();
        health.record(&pick, outcome);
    }
    assert!(health.all_usable_for_test());
}

#[test]
fn without_passive_config_failures_never_eject() {
    let health = OutboundHealth::new(HealthTarget::Static("http://10.0.0.1:80".into()), None);
    for _ in 0..10 {
        let pick = health.pick(&[]).unwrap();
        health.record(&pick, AttemptOutcome::Failure);
    }
    assert!(health.all_usable_for_test());
    assert!(health.count_timeout());
    assert!(!health.is_failure_status(503));
}

#[test]
fn passive_policy_reports_count_timeout_and_failure_statuses() {
    let mut config = passive(3, 50);
    config.count_timeout = false;
    let health = OutboundHealth::new(HealthTarget::Static("http://10.0.0.1:80".into()), Some(&config));
    assert!(!health.count_timeout());
    assert!(health.is_failure_status(503));
    assert!(!health.is_failure_status(404));
}

#[test]
fn one_bad_endpoint_is_ejected_without_failing_the_pool() {
    let endpoints = [addr(1), addr(2), addr(3)];
    let health = pool(&endpoints, Some(&passive(2, 50)));
    fail_endpoint(&health, addr(1), 2);
    for _ in 0..9 {
        let pick = health.pick(&[]).unwrap();
        assert_ne!(pick.addr(), Some(addr(1)), "the ejected endpoint is skipped");
        assert!(pick.url().starts_with("http://10.0.0."));
    }
}

#[test]
fn max_ejection_percent_caps_ejected_endpoints() {
    let endpoints = [addr(1), addr(2), addr(3), addr(4)];
    let health = pool(&endpoints, Some(&passive(1, 50)));
    fail_endpoint(&health, addr(1), 1);
    fail_endpoint(&health, addr(2), 1);
    fail_endpoint(&health, addr(3), 1);
    let open = health
        .current()
        .dests
        .iter()
        .filter(|dest| dest.state.is_failure_ejected())
        .count();
    assert_eq!(open, 2, "50% of four endpoints may be ejected");
    assert!(health.pick(&[]).is_ok());

    // A zero percent disables the cap.
    let health = pool(&endpoints, Some(&passive(1, 0)));
    for endpoint in endpoints {
        fail_endpoint(&health, endpoint, 1);
    }
    assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));
}

#[test]
fn shrink_before_failure_uses_the_smaller_ejection_cap() {
    with_ready_endpoints(&[1, 2, 3, 4], |health, publish| {
        let first = dest_for(health, addr(1));
        let in_flight = dest_for(health, addr(2));
        health.record(&first, AttemptOutcome::Failure);
        publish(&[1, 2]);
        health.record(&in_flight, AttemptOutcome::Failure);

        assert!(first.state.is_failure_ejected());
        assert!(!in_flight.state.is_failure_ejected());
        assert_eq!(health.pick(&[]).unwrap().addr(), Some(addr(2)));
    });
}

#[test]
fn shrink_after_ejection_preserves_existing_cooldowns() {
    with_ready_endpoints(&[1, 2, 3, 4], |health, publish| {
        fail_endpoint(health, addr(1), 1);
        fail_endpoint(health, addr(2), 1);
        publish(&[1, 2]);

        assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));
        assert!(dest_for(health, addr(1)).state.is_failure_ejected());
        assert!(dest_for(health, addr(2)).state.is_failure_ejected());
    });
}

const SERVICE_KEY: &str = "outbound-shrink/pool";

#[test]
fn stale_section_read_cannot_replace_an_ejected_destination() {
    for eject_before_resume in [true, false] {
        with_ready_endpoints(&[1], |health, publish| {
            let ready_section = || get_roundrobin_store().ready_section_for_port(SERVICE_KEY, Some(8080));
            // Pause one reader after it observes A. A second request selects X.
            let mut observed_a = Some(ready_section().unwrap());
            publish(&[2]);
            let x = health.pick(&[]).unwrap();
            assert_eq!(x.addr(), Some(addr(2)));
            if eject_before_resume {
                health.record(&x, AttemptOutcome::Failure);
            }

            // Resume the old read. Any decision to publish must recheck discovery under the lock.
            let resumed = health.service_snapshot("http", || {
                observed_a.take().or_else(|| {
                    assert!(health.rebuild_lock.is_locked());
                    ready_section()
                })
            });
            if !eject_before_resume {
                health.record(&x, AttemptOutcome::Failure);
            }
            assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));
            assert!(matches!(&*resumed.dests, [dest] if Arc::ptr_eq(dest, &x)));
        });
    }
}

fn with_ready_endpoints(initial: &[u8], test: impl FnOnce(&OutboundHealth, &dyn Fn(&[u8]))) {
    use crate::backends::degrade_threshold::GLOBAL_STORE_TEST_LOCK;
    use crate::backends::discovery::get_service_discovery_coordinator;
    use k8s_openapi::api::discovery::v1::{Endpoint, EndpointPort, EndpointSlice};
    use std::collections::{HashMap, HashSet};

    const SLICE_KEY: &str = "outbound-shrink/pool-slice";

    let _guard = GLOBAL_STORE_TEST_LOCK.lock();
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let coordinator = get_service_discovery_coordinator();
            coordinator.update_endpoint_slices(HashMap::new(), HashMap::new(), HashSet::from([SLICE_KEY.into()]));
            coordinator.update_services(HashMap::new(), HashMap::new(), HashSet::from([SERVICE_KEY.into()]));
        }
    }
    let _cleanup = Cleanup;
    let publish = |endpoints: &[u8]| {
        let slice = EndpointSlice {
            metadata: kube::api::ObjectMeta {
                namespace: Some("outbound-shrink".into()),
                name: Some("pool-slice".into()),
                labels: Some(
                    [(
                        edgion_resources::constants::labels::k8s::SERVICE_NAME.into(),
                        "pool".into(),
                    )]
                    .into(),
                ),
                ..Default::default()
            },
            address_type: "IPv4".into(),
            endpoints: endpoints
                .iter()
                .map(|&i| Endpoint {
                    addresses: vec![addr(i).ip().to_string()],
                    ..Default::default()
                })
                .collect(),
            ports: Some(vec![EndpointPort {
                port: Some(8080),
                ..Default::default()
            }]),
        };
        get_roundrobin_store().update_data_only(
            HashMap::new(),
            HashMap::from([(SLICE_KEY.into(), slice)]),
            &HashSet::new(),
        );
    };
    publish(initial);
    let mut policy = passive(1, 50);
    policy.ejection_time = "5m".into();
    let health = OutboundHealth::new(
        HealthTarget::Service {
            service_key: SERVICE_KEY.into(),
            port: Some(8080),
            scheme: "http",
        },
        Some(&policy),
    );
    test(&health, &publish);
}

#[test]
fn retry_pick_avoids_tried_endpoints_until_none_remain() {
    let endpoints = [addr(1), addr(2)];
    let health = pool(&endpoints, None);
    for _ in 0..4 {
        assert_eq!(health.pick(&[addr(1)]).unwrap().addr(), Some(addr(2)));
    }
    let both = [addr(1), addr(2)];
    assert!(
        health.pick(&both).is_ok(),
        "a retry reuses a tried endpoint when nothing else remains"
    );

    // An ejected untried endpoint is not a substitute.
    let health = pool(&endpoints, Some(&passive(1, 0)));
    fail_endpoint(&health, addr(2), 1);
    assert_eq!(health.pick(&[addr(1)]).unwrap().addr(), Some(addr(1)));
}

#[test]
fn active_verdicts_are_per_endpoint_and_lift_passive_ejection() {
    let endpoints = [addr(1), addr(2)];
    let health = pool(&endpoints, Some(&passive(1, 0)));
    let probe = active(2, 2);
    let first = dest_for(&health, addr(1));

    health.record_active(&first, &probe, false);
    assert!(health.pick(&[addr(2)]).unwrap().addr() == Some(addr(1)));
    health.record_active(&first, &probe, false);
    for _ in 0..4 {
        assert_eq!(health.pick(&[]).unwrap().addr(), Some(addr(2)));
    }

    // Recovery needs the healthy threshold; it also clears a passive ejection.
    fail_endpoint(&health, addr(2), 1);
    let second = dest_for(&health, addr(2));
    health.record_active(&first, &probe, true);
    assert_eq!(health.pick(&[]).err(), Some(PickError::Unhealthy));
    health.record_active(&first, &probe, true);
    health.record_active(&second, &probe, true);
    assert!(!second.is_usable(), "one active success is below the healthy threshold");
    health.record_active(&second, &probe, true);
    assert!(health.all_usable_for_test());
}

#[test]
fn unsafe_endpoints_are_skipped_and_reported_as_no_endpoint() {
    let loopback = SocketAddr::from(([127, 0, 0, 1], 8080));
    let health = pool(&[loopback], None);
    assert_eq!(health.pick(&[]).err(), Some(PickError::NoEndpoint));
    assert!(health.probe_targets().is_empty());

    let health = pool(&[loopback, addr(9)], None);
    for _ in 0..3 {
        assert_eq!(health.pick(&[]).unwrap().addr(), Some(addr(9)));
    }
    assert_eq!(pool(&[], None).pick(&[]).err(), Some(PickError::NoEndpoint));
}

#[test]
fn churn_carries_state_of_remaining_endpoints_and_prunes_departed_ones() {
    let config = passive(1, 0).resolve();
    let previous = carry_over(&[], vec![addr(2), addr(3), addr(5), addr(6)], "https", Some(&config));
    let loopback = SocketAddr::from(([127, 0, 0, 1], 8080));
    let expected = vec![addr(1), addr(2), addr(4), addr(6), loopback];
    let next = carry_over(&previous, expected.clone(), "https", Some(&config));
    assert_eq!(
        next.iter().map(|dest| dest.addr().unwrap()).collect::<Vec<_>>(),
        expected
    );
    assert!(Arc::ptr_eq(&next[1], &previous[0]));
    assert!(Arc::ptr_eq(&next[3], &previous[3]));
    assert!(next[2].dial_allowed);
    assert_eq!(next[2].url(), "https://10.0.0.4:8080");
    assert!(!next[4].dial_allowed);
}

#[test]
fn authority_attempts_and_retries_only_observe_active_pool_health() {
    let health = pool(&[addr(1), addr(2)], Some(&passive(1, 50)));
    let first = health.pick_pool().unwrap();
    health.record(&first, AttemptOutcome::Failure);
    health.record(&health.pick_pool().unwrap(), AttemptOutcome::Failure);
    assert!(first.is_usable());
    let in_flight = health.pick_pool().unwrap();

    let check = active(1, 1);
    health.record_active(health.pool(), &check, false);
    health.record(&in_flight, AttemptOutcome::Success);
    assert!(!first.is_usable());
    assert_eq!(health.pick_pool().err(), Some(PickError::Unhealthy));
    assert!(health.pick(&[]).is_ok());
    health.record_active(health.pool(), &check, true);
    assert!(health.pick_pool().is_ok());
}
