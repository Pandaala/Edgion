use super::*;
use edgion_resources::resources::edgion_backend_traffic_policy::{PolicyTargetKey, PolicyTargetKind};

#[test]
fn ai_runtime_store_collector_reports_populated_stores() {
    let credential_outliers = crate::ai::AiCredentialOutlierStore::new();
    let adaptive_telemetry = crate::ai::AdaptiveTelemetryStore::new();
    let target = PolicyTargetKey {
        target_kind: PolicyTargetKind::EdgionBackend,
        namespace: "default".to_string(),
        name: "provider".to_string(),
    };
    credential_outliers.configure_backend(target.clone(), None, ["primary".to_string()]);
    let telemetry_key =
        crate::ai::AdaptiveTelemetryKey::new("route-uid".to_string(), "rule".to_string(), target, "model".to_string())
            .unwrap();
    adaptive_telemetry.reconcile_keys(&std::collections::HashSet::from([telemetry_key]));

    let (credential_stats, telemetry_stats) =
        collect_ai_runtime_store_counts(&credential_outliers, &adaptive_telemetry);
    assert_eq!(credential_stats.count, 1);
    assert_eq!(telemetry_stats.count, 1);
}

#[test]
fn store_stats_response_serializes() {
    let client_caches = ClientCachesStats {
        by_kind: std::collections::BTreeMap::from([("GatewayClass".to_string(), 3)]),
    };
    let resp = StoreStatsResponse {
        response_cache: Default::default(),
        metrics: Default::default(),
        plugin_publication: Default::default(),
        plugin_publication_inventory: Default::default(),
        wasm_admission: crate::plugins::http::wasm::admission::stats(),
        #[cfg(feature = "wasm")]
        wasm_oci_cache: crate::plugins::http::wasm::oci::cache::OciMemoryCacheStats {
            entries: 0,
            keys: Vec::new(),
            retained_bytes: 0,
        },
        http_routes: crate::routes::http::HttpRouteManagerStats {
            exact_domains: 0,
            wildcard_domains: 0,
            has_catch_all: false,
            http_routes: 0,
            listener_count: 0,
        },
        grpc_routes: crate::routes::grpc::GrpcRouteManagerStats {
            grpc_routes: 0,
            resource_keys: 0,
            route_units_cache: 0,
            listener_count: 0,
        },
        tcp_routes: crate::routes::tcp::TcpRouteManagerStats {
            binding_count: 0,
            binding_keys: vec![],
            route_cache: 0,
            listener_count: 0,
            total_routes_in_tables: 0,
        },
        udp_routes: crate::routes::udp::UdpRouteManagerStats {
            route_cache: 0,
            listener_count: 0,
            total_routes_in_tables: 0,
        },
        tls_routes: crate::routes::tls::TlsRouteManagerStats {
            route_cache: 0,
            listener_count: 0,
            total_candidate_entries_in_tables: 0,
        },
        gateway_config: GatewayConfigStats { gateways: 0 },
        listener_gateway_info: crate::runtime::store::listener_gateway_info::ListenerGatewayInfoStats {
            binding_keys: Vec::new(),
            binding_count: 0,
            listener_count: 0,
            total_entries: 0,
        },
        gateway_tls_matcher: crate::runtime::matching::tls::GatewayTlsMatcherStats {
            eligible_listener_count: 0,
            eligible_listener_keys: Vec::new(),
            listener_count: 0,
            is_empty: true,
        },
        tls_store: TlsStoreStats {
            entries: 0,
            valid: 0,
            invalid: 0,
        },
        tls_cert_matcher: TlsCertMatcherStats { listener_count: 0 },
        link_sys_store: LinkSysStoreStats { resources: 0 },
        lb_policies: std::collections::BTreeMap::new(),
        backend_tls_policy: crate::backends::policy::BackendTLSPolicyStoreStats {
            policies: 0,
            reverse_index_targets: 0,
            invalid_index_targets: 0,
        },
        gateway_class_store: client_caches.gateway_class_stats(),
        edgion_gateway_config_store: SimpleCountStats { count: 0 },
        egc_bindings: Default::default(),
        client_caches,
        service_discovery: crate::backends::discovery::ServiceDiscoveryStatsSnapshot::default(),
        health_status_store: SimpleCountStats { count: 0 },
        outlier_detection_store: SimpleCountStats { count: 0 },
        health_check_config_store: SimpleCountStats { count: 0 },
        gateway_backend_tls_store: SimpleCountStats { count: 0 },
        edgion_config_data_store: SimpleCountStats { count: 0 },
        edgion_backend_store: EdgionBackendStoreStats {
            count: 0,
            keys: Vec::new(),
        },
        ai_credential_outlier_store: SimpleCountStats { count: 0 },
        adaptive_telemetry_store: SimpleCountStats { count: 0 },
        link_sys_runtime: LinkSysRuntimeStats {
            count: 0,
            keys: Vec::new(),
            redis_clients: 0,
            etcd_clients: 0,
            es_clients: 0,
            kafka_clients: 0,
            webhook_clients: 0,
            httpdns_clients: 0,
            otlp_clients: 0,
            otlp_retiring_clients: 0,
        },
        plugin_store_v2: PluginStoreStatsV2 {
            total: 0,
            by_kind: std::collections::BTreeMap::new(),
        },
        stream_plugin_store_v2: PluginStoreStatsV2 {
            total: 0,
            by_kind: std::collections::BTreeMap::new(),
        },
        dns_answer_cache: DnsAnswerCacheStoreStats {
            upstream: Default::default(),
            egress: Default::default(),
            request_egress: Default::default(),
        },
        dns_endpoint_table: Default::default(),
    };
    let json = serde_json::to_value(&resp).unwrap();
    assert!(json.is_object());
    // Residue detection exempts `entries` and requires `in_flight` to reach zero.
    for instance in ["upstream", "egress", "request_egress"] {
        assert_eq!(json["dns_answer_cache"][instance]["entries"], 0);
        assert_eq!(json["dns_answer_cache"][instance]["in_flight"], 0);
        assert!(json["dns_answer_cache"][instance]["in_flight_keys"].is_array());
    }
    assert!(json["wasm_admission"]["limits"]["max_instances"].is_u64());
    for name in [
        "guest_bytes",
        "instances",
        "preparations",
        "idle_instances",
        "idle_guest_bytes",
    ] {
        assert!(json["wasm_admission"][name].is_u64(), "{name}");
    }
    #[cfg(feature = "wasm")]
    {
        assert_eq!(json["wasm_oci_cache"]["entries"], 0);
        assert_eq!(json["wasm_oci_cache"]["retained_bytes"], 0);
        assert_eq!(json["wasm_oci_cache"]["keys"], serde_json::json!([]));
    }
    #[cfg(not(feature = "wasm"))]
    assert!(json.get("wasm_oci_cache").is_none());
    assert_eq!(json["tls_routes"]["total_candidate_entries_in_tables"], 0);
    assert_eq!(json["udp_routes"]["total_routes_in_tables"], 0);
    assert!(json.get("client_caches").is_some());
    assert_eq!(json["gateway_class_store"]["count"], 3);
    assert_eq!(json["client_caches"]["by_kind"]["GatewayClass"], 3);
    assert!(json.get("service_discovery").is_some());
    assert!(json.get("service_store").is_none());
    assert!(json.get("ep_slice_store").is_none());
    assert!(json.get("edgion_backend_store").is_some());
    assert_eq!(json["ai_credential_outlier_store"]["count"], 0);
    assert_eq!(json["adaptive_telemetry_store"]["count"], 0);
    assert_eq!(json["link_sys_runtime"]["otlp_clients"], 0);
    assert_eq!(json["link_sys_runtime"]["count"], 0);
    assert_eq!(json["link_sys_runtime"]["keys"], serde_json::json!([]));
    assert_eq!(json["link_sys_runtime"]["kafka_clients"], 0);
    assert_eq!(json["link_sys_runtime"]["webhook_clients"], 0);
    assert_eq!(json["link_sys_runtime"]["httpdns_clients"], 0);
    assert_eq!(json["link_sys_runtime"]["otlp_retiring_clients"], 0);
    assert!(json.get("plugin_store_v2").is_some());
    assert!(json.get("stream_plugin_store_v2").is_some());
    assert!(json.get("plugin_store").is_none());
    assert!(json.get("stream_plugin_store").is_none());
}

#[test]
fn gateway_class_diagnostic_uses_received_inventory_membership() {
    for (received, expected) in [(None, 0), (Some(3), 3), (Some(0), 0), (Some(1), 1)] {
        let mut by_kind = std::collections::BTreeMap::from([("Gateway".to_string(), 17)]);
        if let Some(count) = received {
            by_kind.insert("GatewayClass".to_string(), count);
        }
        let client_caches = ClientCachesStats { by_kind };
        let gateway_class_store = client_caches.gateway_class_stats();
        assert_eq!(gateway_class_store.count, expected);
        let json = serde_json::json!({
            "gateway_class_store": gateway_class_store,
            "client_caches": client_caches,
        });
        assert_eq!(json["gateway_class_store"]["count"], expected);
        if received.is_some() {
            assert_eq!(json["client_caches"]["by_kind"]["GatewayClass"], expected);
        }
    }
}
