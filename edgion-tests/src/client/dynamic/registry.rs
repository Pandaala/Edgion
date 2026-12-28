// Scenario registry. To add a new scenario, append a single entry to this list.

use crate::dynamic::scenario::Scenario;

/// All registered dynamic scenarios.
pub fn all() -> Vec<&'static Scenario> {
    scenarios_for_fixture(std::env::var("EDGION_TEST_METRICS_LIFETIME").as_deref() == Ok("1"))
}

fn scenarios_for_fixture(metrics_lifetime: bool) -> Vec<&'static Scenario> {
    let mut scenarios = vec![
        crate::dynamic::scenarios::proxy_rewrite_host::SCENARIO,
        crate::dynamic::scenarios::jwt_claim_headers::SCENARIO,
        crate::dynamic::scenarios::rest_to_graphql::SCENARIO,
        crate::dynamic::scenarios::ai_messages_binding::SCENARIO,
        crate::dynamic::scenarios::grpc_json_transcoder::SCENARIO,
        crate::dynamic::scenarios::graphql_rate_limit::SCENARIO,
        crate::dynamic::scenarios::graphql_operation_router::SCENARIO,
        crate::dynamic::scenarios::graphql_guard::SCENARIO,
        crate::dynamic::scenarios::response_cache::SCENARIO,
        crate::dynamic::scenarios::graphql_safelist::SCENARIO,
        crate::dynamic::scenarios::duplicate_host_policy_hot_reload::SCENARIO,
        crate::dynamic::scenarios::shared_http_policy_admission::SCENARIO,
        crate::dynamic::scenarios::preflight_policy_hot_reload::SCENARIO,
        crate::dynamic::scenarios::egc_runtime_hot_reload::SCENARIO,
        crate::dynamic::scenarios::downstream_ecdh_curves::SCENARIO,
        crate::dynamic::scenarios::cors_validation::SCENARIO,
        crate::dynamic::scenarios::acme_gatewayref_ownership::SCENARIO,
        crate::dynamic::scenarios::http_route_named_parameter_precedence::SCENARIO,
        crate::dynamic::scenarios::http_route_path_prefix_trailing_slash::SCENARIO,
        crate::dynamic::scenarios::http_route_duplicate_headers::SCENARIO,
        crate::dynamic::scenarios::ext_proc_tls_policy_recovery::SCENARIO,
        crate::dynamic::scenarios::plugin_policy::SCENARIO,
        crate::dynamic::scenarios::delegation_parentref_gateway_collision::HTTP_SCENARIO,
        crate::dynamic::scenarios::delegation_parentref_gateway_collision::GRPC_SCENARIO,
        crate::dynamic::scenarios::request_mirror_reference_grant::SCENARIO,
        crate::dynamic::scenarios::route_reference_grant::SCENARIO,
        crate::dynamic::scenarios::gateway_tls_reference_grant::SCENARIO,
        crate::dynamic::scenarios::route_extension_ref_outcome::SCENARIO,
        crate::dynamic::scenarios::service_degrade_threshold::SCENARIO,
        crate::dynamic::scenarios::service_slice_source_index::SCENARIO,
        crate::dynamic::scenarios::link_sys_disabled_tls::SCENARIO,
        crate::dynamic::scenarios::link_sys_provider_replacement::SCENARIO,
        crate::dynamic::scenarios::direct_endpoint_port_resolution::SCENARIO,
        crate::dynamic::scenarios::all_endpoint_status_tls::SCENARIO,
        crate::dynamic::scenarios::encrypted_active_health_checks::SCENARIO,
        crate::dynamic::scenarios::ai_responses_continuation::SCENARIO,
        crate::dynamic::scenarios::ai_backend_lifecycle::SCENARIO,
        crate::dynamic::scenarios::ai_backend_policy_integration::SCENARIO,
        crate::dynamic::scenarios::ai_backend_secret_rotation::SCENARIO,
        crate::dynamic::scenarios::ai_backend_weighted::SCENARIO,
        crate::dynamic::scenarios::ai_guard_ordering::SCENARIO,
        crate::dynamic::scenarios::gateway_dynamic::SCENARIO,
        crate::dynamic::scenarios::dsl_dynamic::SCENARIO,
        crate::dynamic::scenarios::dsl_query_lookup::SCENARIO,
        crate::dynamic::scenarios::dsl_xml_dynamic::SCENARIO,
        crate::dynamic::scenarios::dsl_terminate_dynamic::SCENARIO,
        crate::dynamic::scenarios::body_dynamic::SCENARIO,
        crate::dynamic::scenarios::condition_refs_dynamic::SCENARIO,
        crate::dynamic::scenarios::credential_injector_dynamic::SCENARIO,
        crate::dynamic::scenarios::csrf_secret_rotation::SCENARIO,
        crate::dynamic::scenarios::oidc_session_expiry::SCENARIO,
        crate::dynamic::scenarios::json_schema_validation::SCENARIO,
        crate::dynamic::scenarios::form_json_transform::SCENARIO,
        crate::dynamic::scenarios::basic_auth_dynamic::SCENARIO,
        crate::dynamic::scenarios::auth_claim_headers::SCENARIO,
        crate::dynamic::scenarios::basic_auth_dynamic::GROUPED_SCENARIO,
        crate::dynamic::scenarios::rate_limit_local_dynamic::SCENARIO,
        crate::dynamic::scenarios::rate_limit_local_overflow::SCENARIO,
        crate::dynamic::scenarios::request_id_dynamic::SCENARIO,
        crate::dynamic::scenarios::request_access_policy_hmac_dynamic::SCENARIO,
        crate::dynamic::scenarios::route_delegation_dynamic::SCENARIO,
        crate::dynamic::scenarios::grpc_route_delegation_dynamic::SCENARIO,
        crate::dynamic::scenarios::observed_gen_high_freq::SCENARIO,
        crate::dynamic::scenarios::btlsp_ref_flap::SCENARIO,
        crate::dynamic::scenarios::edgion_config_data_ref_flap::SCENARIO,
        crate::dynamic::scenarios::region_route_validation::SCENARIO,
        crate::dynamic::scenarios::sp_backend_change::SCENARIO,
        crate::dynamic::scenarios::sp_weighted::SCENARIO,
        crate::dynamic::scenarios::canary_hot_swap::SCENARIO,
        crate::dynamic::scenarios::dns_resolution_flap::SCENARIO,
        crate::dynamic::scenarios::tcp_esp_reload::SCENARIO,
        crate::dynamic::scenarios::gateway_connection_limit_reload::SCENARIO,
        crate::dynamic::scenarios::tls_route_attachments::SCENARIO,
        crate::dynamic::scenarios::tls_route_plugins_reload::SCENARIO,
        crate::dynamic::scenarios::gateway_class_params_flap::SCENARIO,
        crate::dynamic::scenarios::edgion_tls_last_known_good::SCENARIO,
        crate::dynamic::scenarios::allowed_san_regex_ignore_case::SCENARIO,
        crate::dynamic::scenarios::header_cert_headers::SCENARIO,
        crate::dynamic::scenarios::waf_dynamic::SCENARIO,
        crate::dynamic::scenarios::waf_dynamic::EXPENSIVE_SCENARIO,
        crate::dynamic::scenarios::wasm_runtime_ownership::SCENARIO,
        crate::dynamic::scenarios::l4_timeout_hot_reload::SCENARIO,
        crate::dynamic::scenarios::retained_listener_handles::SCENARIO,
    ];
    if metrics_lifetime {
        scenarios.push(crate::dynamic::scenarios::metrics_lifetime::SCENARIO);
    }
    scenarios
}

/// Look up a scenario by id.
pub fn find(id: &str) -> Option<&'static Scenario> {
    all().into_iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    #[test]
    fn metrics_lifetime_requires_its_explicit_fixture() {
        let ordinary = super::scenarios_for_fixture(false);
        assert!(!ordinary.iter().any(|scenario| scenario.id == "MetricsLifetime"));
        let dedicated = super::scenarios_for_fixture(true);
        assert_eq!(dedicated.len(), ordinary.len() + 1);
        assert_eq!(
            dedicated
                .iter()
                .filter(|scenario| scenario.id == "MetricsLifetime")
                .count(),
            1
        );
        for scenario in ordinary {
            assert!(dedicated.iter().any(|candidate| candidate.id == scenario.id));
        }
    }
}
