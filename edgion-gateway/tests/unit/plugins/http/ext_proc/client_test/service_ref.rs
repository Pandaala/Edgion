use std::net::SocketAddr;

use super::tests::{actual_client, actual_owner};
use super::*;
use crate::backends::discovery::get_service_discovery_coordinator;
use edgion_resources::plugin_configs::ExtProcConfig;
use edgion_resources::resources::refs::plugin_fields::PreparedPluginReferences;
use serde_json::json;

// The discovery coordinator and egress policy are process-wide.
const TEST_MODULE: &str = "plugins::http::ext_proc::client::service_ref";
const NAME: &str = "extproc-test";
const SERVICE_PORT: u16 = 9000;
const TLS_NAME: &str = "extproc-test.default.svc";

fn publish_service() {
    let service = serde_json::from_value(json!({
        "metadata":{"namespace":"default","name":NAME,"uid":"extproc-service"},
        "spec":{"ports":[{"name":"grpc","port":SERVICE_PORT,"targetPort":"processor","protocol":"TCP"}]}
    }))
    .unwrap();
    get_service_discovery_coordinator().update_services(
        HashMap::from([(format!("default/{NAME}"), Arc::new(service))]),
        Default::default(),
        Default::default(),
    );
}

fn publish_endpoint(addr: SocketAddr, ready: bool) {
    let slice_name = format!("processor-{}", addr.port());
    let slice = serde_json::from_value(json!({
        "metadata":{"namespace":"default","name":slice_name,"uid":slice_name,"labels":{"kubernetes.io/service-name":NAME}},
        "addressType":"IPv4",
        "ports":[{"name":"grpc","port":addr.port(),"protocol":"TCP"}],
        "endpoints":[{"addresses":[addr.ip().to_string()],"conditions":{"ready":ready}}]
    })).unwrap();
    get_service_discovery_coordinator().update_endpoint_slices(
        Default::default(),
        HashMap::from([(format!("default/{slice_name}"), Arc::new(slice))]),
        Default::default(),
    );
}

fn config() -> ExtProcConfig {
    serde_json::from_value(json!({"grpcService":{"serviceRef":{"name":NAME,"port":SERVICE_PORT},"timeoutMs":2000}}))
        .unwrap()
}

#[tokio::test]
async fn channel_cache_bounds_do_not_limit_service_membership() {
    crate::test_subprocess::assert_in_subprocess_async(
        TEST_MODULE,
        "channel_cache_bounds_do_not_limit_service_membership",
        "EDGION_EXTPROC_SERVICE_CHILD",
        "cache",
        || async {
            publish_service();
            let endpoints: Vec<SocketAddr> = (0..SERVICE_CHANNEL_CAP + 2)
                .map(|idx| SocketAddr::from(([127, 0, 0, 1], 20_000 + idx as u16)))
                .collect();
            for &addr in &endpoints {
                publish_endpoint(addr, true);
            }
            let client = actual_client(&config()).unwrap();
            let ExtProcTargetRuntime::Service(service) = client.runtime.as_ref() else {
                panic!("expected a Service runtime");
            };
            // Inspect actual cached channels after selection. No listener is
            // needed here because selection creates channels lazily.
            for expected in endpoints.iter().cycle().take(endpoints.len() * 2) {
                let _channel = service.next_channel().unwrap();
                let pool = service.pool.lock();
                assert!(pool.channels.len() <= SERVICE_CHANNEL_CAP);
                assert!(pool.channels.contains_key(expected));
            }
            assert_eq!(service.pool.lock().channels.len(), SERVICE_CHANNEL_CAP);
        },
    )
    .await;
}

#[tokio::test]
async fn target_kind_and_service_namespace_isolate_shared_runtimes() {
    let cfg = config();
    let client = actual_client(&cfg).unwrap();
    assert!(Arc::ptr_eq(&client.runtime, &actual_client(&cfg).unwrap().runtime));
    let direct: ExtProcConfig = serde_json::from_value(json!({
        "grpcService":{"target":format!("{TLS_NAME}:{SERVICE_PORT}"),"timeoutMs":2000}
    }))
    .unwrap();
    assert!(!Arc::ptr_eq(&client.runtime, &actual_client(&direct).unwrap().runtime));

    let mut other_owner = actual_owner(&cfg);
    other_owner.metadata.namespace = Some("other".into());
    let prepared = PreparedPluginReferences::from_plugins(&other_owner);
    let binding = prepared.bind(&other_owner).unwrap();
    let other = ExtProcClient::new(
        &binding.request_entries().next().unwrap(),
        &edgion_common::link_sys_core::outbound_tls::outbound_global_default(),
    )
    .unwrap();
    assert!(!Arc::ptr_eq(&client.runtime, &other.runtime));
}
