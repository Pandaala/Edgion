use super::*;
use crate::backends::discovery::ServiceDiscoveryCoordinator;
use crate::routes::http::session_persistence::{generate_scoped_session_token, generate_session_token};
use edgion_resources::constants::labels::k8s::SERVICE_NAME;
use k8s_openapi::api::core::v1::Service;
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointConditions, EndpointPort, EndpointSlice};
use kube::api::ObjectMeta;
use pingora_load_balancing::Backend;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr as StdSocketAddr;
use std::num::NonZeroU16;

fn test_section() -> ServiceSectionKey {
    ServiceSectionKey::Number(NonZeroU16::new(8080).unwrap())
}

fn backend(addr: StdSocketAddr) -> Arc<LbBackend> {
    Arc::new(LbBackend::new(Backend {
        addr: SocketAddr::Inet(addr),
        weight: 1,
        ext: Default::default(),
    }))
}

/// Round-trip test: a session token derived from the backend cell address via
/// `SocketAddr::to_string()` must resolve back through the affinity map for
/// both IPv4 and IPv6 backends. Mis-formatted forms must NOT resolve.
#[test]
fn sp_affinity_round_trip_ipv4_and_ipv6() {
    let v4: StdSocketAddr = "10.0.0.1:8080".parse().unwrap();
    let v6: StdSocketAddr = "[::1]:30001".parse().unwrap();
    let backends = Arc::new(vec![backend(v4), backend(v6)]);
    let map = build_sp_affinity_map(backends.iter().map(Arc::as_ref), None);
    let lookup = |token: &str| map.get(token).copied();

    // Token format: backend cell address formatted with `SocketAddr::to_string()`.
    let v4_token = generate_session_token(&v4.to_string());
    let v6_token = generate_session_token(&v6.to_string());
    assert_eq!(lookup(&v4_token), Some(v4));
    assert_eq!(lookup(&v6_token), Some(v6));

    // Unbracketed IPv6 form (`::1:30001`, from `format!("{}:{}", ip, port)`)
    // must NOT resolve — it is not a valid `SocketAddr::to_string()` output.
    let v6_unbracketed = generate_session_token(&format!("{}:{}", v6.ip(), v6.port()));
    assert_eq!(lookup(&v6_unbracketed), None);

    // Token built from a rewritten peer port must NOT resolve: session tokens
    // key off the cell address, not the post-rewritten peer address.
    let v6_rewritten_port = generate_session_token("[::1]:8080");
    assert_eq!(lookup(&v6_rewritten_port), None);
}

#[test]
fn scoped_affinity_views_are_isolated_and_never_registered_globally() {
    let addr: StdSocketAddr = "10.0.0.8:8080".parse().unwrap();
    let svc = "ns/scoped-affinity";
    let backends: Arc<[Arc<LbBackend>]> = Arc::from(vec![backend(addr)]);
    let first_scope = "edgion.io/EdgionBackend/ns/first\0core/Service/ns/scoped-affinity";
    let second_scope = "edgion.io/EdgionBackend/ns/second\0core/Service/ns/scoped-affinity";
    let first = sp_affinity_get_or_build_scoped(svc, &test_section(), Some(first_scope), || backends.clone());
    let second = sp_affinity_get_or_build_scoped(svc, &test_section(), Some(second_scope), || backends.clone());

    let first_token = generate_scoped_session_token(Some(first_scope), &addr.to_string());
    let second_token = generate_scoped_session_token(Some(second_scope), &addr.to_string());
    assert_eq!(first.get(&first_token), Some(&addr));
    assert!(!first.contains_key(&second_token));
    assert_eq!(second.get(&second_token), Some(&addr));

    let rebuilt = sp_affinity_get_or_build_scoped(svc, &test_section(), Some(first_scope), || backends.clone());
    assert!(!Arc::ptr_eq(&first, &rebuilt));
}

#[test]
fn scoped_affinity_view_has_the_canonical_endpoint_cap() {
    let svc = "ns/scoped-bounded";
    let scope = "edgion.io/EdgionBackend/ns/agent/uid\0core/Service/ns/scoped-bounded";
    let backends = Arc::from(
        (0..=SP_AFFINITY_MAX_PER_SERVICE)
            .map(|index| {
                let third = ((index / 254) % 254 + 1) as u8;
                let fourth = (index % 254 + 1) as u8;
                backend(StdSocketAddr::from(([10, 1, third, fourth], 8080)))
            })
            .collect::<Vec<_>>(),
    );
    let view = sp_affinity_get_or_build_scoped(svc, &test_section(), Some(scope), || backends);
    assert_eq!(view.len(), SP_AFFINITY_MAX_PER_SERVICE);
}

fn publish_affinity_service(coordinator: &ServiceDiscoveryCoordinator, address: &str, uid: &str) {
    coordinator.replace_services(&HashMap::from([(
        "default/affinity".to_string(),
        Arc::new(Service {
            metadata: ObjectMeta {
                namespace: Some("default".to_string()),
                name: Some("affinity".to_string()),
                uid: Some("service-uid".to_string()),
                ..Default::default()
            },
            spec: Some(k8s_openapi::api::core::v1::ServiceSpec {
                ports: Some(vec![k8s_openapi::api::core::v1::ServicePort {
                    port: 8080,
                    protocol: Some("TCP".to_string()),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        }),
    )]));
    coordinator.update_endpoint_slices(
        HashMap::new(),
        HashMap::from([(
            "default/affinity-slice".to_string(),
            Arc::new(EndpointSlice {
                metadata: ObjectMeta {
                    namespace: Some("default".to_string()),
                    name: Some("affinity-slice".to_string()),
                    uid: Some(uid.to_string()),
                    labels: Some(BTreeMap::from([(SERVICE_NAME.to_string(), "affinity".to_string())])),
                    ..Default::default()
                },
                address_type: "IPv4".to_string(),
                endpoints: vec![Endpoint {
                    addresses: vec![address.to_string()],
                    conditions: Some(EndpointConditions {
                        ready: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ports: Some(vec![EndpointPort {
                    port: Some(8080),
                    ..Default::default()
                }]),
            }),
        )]),
        HashSet::new(),
    );
}

#[test]
fn late_affinity_build_stays_with_its_captured_projection() {
    let coordinator = ServiceDiscoveryCoordinator::new();
    let service = "default/affinity";
    publish_affinity_service(&coordinator, "10.4.0.1", "slice-a");
    let old = coordinator.load_generation();
    publish_affinity_service(&coordinator, "10.4.0.2", "slice-b");
    let current = coordinator.load_generation();
    let section = test_section();
    let available = current.available(service).unwrap();
    let entries = projection_affinity(available, &section);
    let late = projection_affinity(old.available(service).unwrap(), &section);

    let old_addr: StdSocketAddr = "10.4.0.1:8080".parse().unwrap();
    let new_addr: StdSocketAddr = "10.4.0.2:8080".parse().unwrap();
    assert_eq!(
        late.get(&generate_session_token(&old_addr.to_string())),
        Some(&old_addr)
    );
    assert_eq!(
        entries.get(&generate_session_token(&new_addr.to_string())),
        Some(&new_addr)
    );
    assert!(!entries.contains_key(&generate_session_token(&old_addr.to_string())));
    assert!(Arc::ptr_eq(&entries, &projection_affinity(available, &section)));
}

#[tokio::test(start_paused = true)]
async fn retired_connections_drain_independently_across_same_socket_rebuilds() {
    // The cleaner and the admin count both use the process-wide registry.
    crate::test_subprocess::assert_in_subprocess_async(
        "lb::runtime_state::tests",
        "retired_connections_drain_independently_across_same_socket_rebuilds",
        "EDGION_DRAIN_GENERATIONS_CHILD",
        "held-and-late",
        check_same_socket_drain,
    )
    .await;
}

async fn check_same_socket_drain() {
    use crate::backends::selector::{CapturedServiceSelection, ServiceDegradePolicy};
    use crate::lb::{commit_attempt, finalize_attempt, leastconn::BackendCleaner};
    use edgion_resources::resources::lb_policy::ParsedLBPolicy;

    let coordinator = ServiceDiscoveryCoordinator::new();
    let key = "default/affinity";
    let compiled = crate::routes::http::match_unit::compile_http_backend_fixture(
        serde_json::from_value(serde_json::json!({"name": "affinity", "port": 8080})).unwrap(),
        "default",
        0,
        Arc::new(crate::plugins::PluginRuntime::new()),
    );
    let select = |policy: ParsedLBPolicy| {
        let backend = CapturedServiceSelection::capture(&coordinator, compiled.permitted_service().unwrap())
            .unwrap()
            .select(&Some(policy.clone()), ServiceDegradePolicy::Live(0), None, "", None)
            .unwrap()
            .backend;
        let mut ctx = crate::EdgionHttpContext::new();
        ctx.init_backend_context(
            crate::Rsc::new("Service", "default", "affinity"),
            key.into(),
            crate::backends::ServiceBackendKind::Service,
            Some(0),
        );
        ctx.push_upstream(None, None);
        let upstream = ctx.get_current_upstream_mut().unwrap();
        upstream.lb_policy = Some(policy);
        upstream.lb_backend = Some(backend);
        ctx
    };
    let stats = || coordinator.stats().draining_backends;

    publish_affinity_service(&coordinator, "10.4.0.9", "first");
    let mut first = select(ParsedLBPolicy::LeastConn);
    commit_attempt(first.get_current_upstream_mut().unwrap());
    publish_affinity_service(&coordinator, "10.4.0.9", "second");
    let mut second = select(ParsedLBPolicy::Ewma);
    let mut delayed = select(ParsedLBPolicy::Ewma);
    let mut after_sweep = select(ParsedLBPolicy::Ewma);
    publish_affinity_service(&coordinator, "10.4.0.9", "third");
    let mut third = select(ParsedLBPolicy::LeastConn);
    commit_attempt(third.get_current_upstream_mut().unwrap());
    assert_eq!(stats(), 1, "one held retired connection across two rebuilds");

    commit_attempt(second.get_current_upstream_mut().unwrap());
    assert_eq!(stats(), 2, "a late successful connect registers the retired generation");
    finalize_attempt(second.get_current_upstream_mut().unwrap());

    let backend = second.get_current_upstream().unwrap().lb_backend.as_ref().unwrap();
    let identity = backend.runtime_identity().unwrap();
    assert_eq!(backend.owned_conn(), 0);
    commit_attempt(delayed.get_current_upstream_mut().unwrap());
    // A sweep sampled zero just before this late connection and now tries to remove it.
    assert!(!finish_draining_if_idle(identity, backend));

    finalize_attempt(first.get_current_upstream_mut().unwrap());
    let mut cleaner = BackendCleaner::new();
    cleaner.start();
    wait_for_draining_count(&coordinator, 1).await;
    assert!(Arc::ptr_eq(&all_draining_backends()[0].1, backend));

    drop(delayed);
    wait_for_draining_count(&coordinator, 0).await;
    commit_attempt(after_sweep.get_current_upstream_mut().unwrap());
    assert_eq!(
        stats(),
        1,
        "a retained attempt can connect after the cleaner removed its owner"
    );
    drop(after_sweep);
    wait_for_draining_count(&coordinator, 0).await;
    coordinator.update_services(HashMap::new(), HashMap::new(), HashSet::from([key.to_string()]));
    assert_eq!(stats(), 1, "deleting the Service retains its final scored owner");
    publish_affinity_service(&coordinator, "10.4.0.9", "recreated");
    let mut recreated = select(ParsedLBPolicy::LeastConn);
    commit_attempt(recreated.get_current_upstream_mut().unwrap());
    drop(third);
    wait_for_draining_count(&coordinator, 0).await;
    assert_eq!(
        recreated
            .get_current_upstream()
            .unwrap()
            .lb_backend
            .as_ref()
            .unwrap()
            .owned_conn(),
        1
    );
    cleaner.stop().await;
}

async fn wait_for_draining_count(coordinator: &ServiceDiscoveryCoordinator, expected: usize) {
    use tokio::time::{sleep, timeout, Duration};

    timeout(Duration::from_secs(12), async {
        while coordinator.stats().draining_backends != expected {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the production cleaner must release exactly the idle generation");
}

#[test]
fn sticky_token_from_another_section_is_a_miss() {
    let coordinator = ServiceDiscoveryCoordinator::new();
    coordinator.replace_services(&HashMap::from([(
        "default/affinity".to_string(),
        Arc::new(Service {
            metadata: ObjectMeta {
                namespace: Some("default".to_string()),
                name: Some("affinity".to_string()),
                uid: Some("service-uid".to_string()),
                ..Default::default()
            },
            spec: Some(k8s_openapi::api::core::v1::ServiceSpec {
                ports: Some(vec![
                    k8s_openapi::api::core::v1::ServicePort {
                        name: Some("http".to_string()),
                        port: 80,
                        protocol: Some("TCP".to_string()),
                        ..Default::default()
                    },
                    k8s_openapi::api::core::v1::ServicePort {
                        name: Some("metrics".to_string()),
                        port: 81,
                        protocol: Some("TCP".to_string()),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            }),
            ..Default::default()
        }),
    )]));
    coordinator.update_endpoint_slices(
        HashMap::new(),
        HashMap::from([(
            "default/affinity-slice".to_string(),
            Arc::new(EndpointSlice {
                metadata: ObjectMeta {
                    namespace: Some("default".to_string()),
                    name: Some("affinity-slice".to_string()),
                    uid: Some("slice-dual".to_string()),
                    labels: Some(BTreeMap::from([(SERVICE_NAME.to_string(), "affinity".to_string())])),
                    ..Default::default()
                },
                address_type: "IPv4".to_string(),
                endpoints: vec![Endpoint {
                    addresses: vec!["10.4.0.8".to_string()],
                    conditions: Some(EndpointConditions {
                        ready: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ports: Some(vec![
                    EndpointPort {
                        name: Some("http".to_string()),
                        port: Some(8080),
                        protocol: Some("TCP".to_string()),
                        ..Default::default()
                    },
                    EndpointPort {
                        name: Some("metrics".to_string()),
                        port: Some(8081),
                        protocol: Some("TCP".to_string()),
                        ..Default::default()
                    },
                ]),
            }),
        )]),
        HashSet::new(),
    );

    let http = ServiceSectionKey::Number(NonZeroU16::new(80).unwrap());
    let metrics = ServiceSectionKey::Number(NonZeroU16::new(81).unwrap());
    let http_map = projection_affinity(
        coordinator.load_generation().available("default/affinity").unwrap(),
        &http,
    );
    let http_addr: StdSocketAddr = "10.4.0.8:8080".parse().unwrap();
    let metrics_addr: StdSocketAddr = "10.4.0.8:8081".parse().unwrap();
    assert_eq!(
        http_map.get(&generate_session_token(&http_addr.to_string())),
        Some(&http_addr)
    );
    assert!(
        !http_map.contains_key(&generate_session_token(&metrics_addr.to_string())),
        "a token issued for port 81 must miss the port-80 sticky map"
    );
    let metrics_map = projection_affinity(
        coordinator.load_generation().available("default/affinity").unwrap(),
        &metrics,
    );
    assert_eq!(
        metrics_map.get(&generate_session_token(&metrics_addr.to_string())),
        Some(&metrics_addr)
    );
}

#[test]
fn affinity_builder_borrows_only_the_capped_input_prefix() {
    let backends: Vec<_> = (0..=SP_AFFINITY_MAX_PER_SERVICE)
        .map(|index| {
            backend(StdSocketAddr::from((
                [10, 2, (index / 256) as u8, (index % 256) as u8],
                8080,
            )))
        })
        .collect();
    let visited = std::cell::Cell::new(0);
    let entries = build_sp_affinity_map(
        backends.iter().map(|backend| {
            visited.set(visited.get() + 1);
            assert_eq!(Arc::strong_count(backend), 1);
            backend.as_ref()
        }),
        None,
    );
    assert_eq!(visited.get(), SP_AFFINITY_MAX_PER_SERVICE);
    assert_eq!(entries.len(), SP_AFFINITY_MAX_PER_SERVICE);
    for backend in &backends[..SP_AFFINITY_MAX_PER_SERVICE] {
        let addr = backend.addr.as_inet().unwrap();
        assert_eq!(entries.get(&generate_session_token(&addr.to_string())), Some(addr));
    }
    let excluded = backends[SP_AFFINITY_MAX_PER_SERVICE].addr.as_inet().unwrap();
    assert!(!entries.contains_key(&generate_session_token(&excluded.to_string())));
}
