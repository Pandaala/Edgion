use super::*;
use edgion_common::conf_sync::traits::ConfHandler;
use edgion_resources::resources::edgion_backend::AI_MODEL_NAME_MAX_BYTES;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ai::runtime::backend_store::RuntimeWildcardModel;
use crate::ai::{ResolvedModel, RuntimeAiBackend, RuntimeAiCredentialPool, RuntimeAiEndpoint};
use crate::backends::policy::backend_traffic::BackendTrafficPolicyStore;
use crate::plugins::common::redis_rate_limiter::RedisRateLimiter;
use crate::plugins::PluginRuntime;
use crate::routes::http::match_unit::{compile_http_backend_fixture, CompiledBackend};
use edgion_resources::resources::common::RefDenied;
use edgion_resources::resources::edgion_backend::AiProvider;
use edgion_resources::resources::edgion_plugins::{
    AiBackendSelection, AiBackendSelectionConfig, AiModelRoute, AiModelRouteAction, AiModelRouteMatch,
};
use edgion_resources::HTTPBackendRef;

fn config() -> AiProxyConfig {
    AiProxyConfig {
        api: edgion_resources::resources::edgion_plugins::AiApi::OpenaiChat,
        conversion: None,
        usage_observation: edgion_resources::resources::edgion_plugins::AiUsageObservation::Provider,
        backend_selection: AiBackendSelectionConfig {
            selection_type: AiBackendSelection::Weighted,
        },
        inject_usage_tracking: true,
        on_unknown_model: OnUnknownModel::Reject,
        model_routes: Vec::new(),
        token_quota: None,
    }
}

fn compiled_ai_backend(ref_denied: Option<RefDenied>) -> CompiledBackend {
    crate::routes::http::match_unit::compile_http_backend_fixture(
        HTTPBackendRef {
            name: "provider".to_string(),
            namespace: Some("tenant-b".to_string()),
            port: None,
            weight: Some(1),
            group: Some("edgion.io".to_string()),
            kind: Some("EdgionBackend".to_string()),
            filters: None,
            backend_tls_policy: None,
            ref_denied,
        },
        "tenant-a",
        0,
        Arc::new(PluginRuntime::new()),
    )
}

fn compiled_service_backend(weight: i32) -> CompiledBackend {
    crate::routes::http::match_unit::compile_http_backend_fixture(
        HTTPBackendRef {
            name: "service".to_string(),
            namespace: None,
            port: Some(8080),
            weight: Some(weight),
            group: None,
            kind: Some("Service".to_string()),
            filters: None,
            backend_tls_policy: None,
            ref_denied: None,
        },
        "tenant-a",
        1,
        Arc::new(PluginRuntime::new()),
    )
}

#[test]
fn zero_weight_service_slot_is_protocol_neutral_at_request_gate() {
    let ai = compiled_ai_backend(None);
    assert!(!has_positive_weight_service_backend(&[
        ai.clone(),
        compiled_service_backend(0),
    ]));
    assert!(has_positive_weight_service_backend(&[ai, compiled_service_backend(1),]));
}

#[test]
fn denied_ai_backend_is_invalid_and_never_materialized() {
    let denied = compiled_ai_backend(Some(RefDenied {
        target_namespace: "tenant-b".to_string(),
        target_name: "provider".to_string(),
        reason: Some("NoMatchingReferenceGrant".to_string()),
    }));
    let allowed = compiled_ai_backend(None);

    assert!(!denied.is_permitted_ai_backend());
    assert!(allowed.is_permitted_ai_backend());
    let gate_candidates = [gate_candidate(0, &denied, false).unwrap()];
    assert_eq!(invalid_weight_gate(&gate_candidates, 0), Ok(ConformanceGate::Invalid));
    assert!(ai_candidate_spec(&denied).is_none());
    let (slot, weight, key) = ai_candidate_spec(&allowed).unwrap();
    assert_eq!((slot, weight, key), (0, 1, "tenant-b/provider"));
    let generation = Arc::from(vec![allowed.clone()]);
    let logical = crate::backends::LogicalBackendHandle::new(generation, 0).unwrap();
    assert_eq!(logical.identity(), allowed.identity());
}

#[test]
fn ai_candidate_lookup_borrows_compiled_key_without_allocating() {
    let backend = compiled_ai_backend(None);
    let CompiledBackendTarget::EdgionBackend(target) = backend.target() else {
        panic!("AI fixture must have an AI target");
    };
    let (_, stats) = crate::test_allocation_counter::count_allocation_stats(|| {
        for _ in 0..32 {
            let (slot, weight, key) = ai_candidate_spec(std::hint::black_box(&backend)).unwrap();
            assert_eq!((slot, weight, key), (0, 1, "tenant-b/provider"));
            assert!(std::ptr::eq(key, target.key()));
        }
    });
    assert_eq!(stats.calls, 0);
    assert_eq!(stats.requested_bytes, 0);
    assert!(ai_candidate_spec(&compiled_service_backend(1)).is_none());
    let mut schema = backend.schema().clone();
    schema.group = Some("unsupported.example".into());
    let invalid = crate::routes::http::match_unit::compile_http_backend_fixture(
        schema,
        "tenant-a",
        0,
        Arc::new(PluginRuntime::new()),
    );
    assert!(ai_candidate_spec(&invalid).is_none());
}

#[test]
fn plan_candidates_preserve_slots_weights_and_captured_runtimes_after_refresh() {
    let store = native_admission_store();
    let snapshot = store.snapshot();
    let runtime = snapshot.get_by_key("tenant-b/provider").unwrap();
    store.full_set(&HashMap::new());
    assert!(store.snapshot().get_by_key("tenant-b/provider").is_none());

    let provider = compiled_ai_backend(None);
    let compile = |slot, name: &str| {
        let mut schema = provider.schema().clone();
        schema.name = name.into();
        compile_http_backend_fixture(schema, "tenant-a", slot, Arc::new(PluginRuntime::new()))
    };
    let backends = Arc::from([
        provider.clone(),
        compiled_service_backend(0),
        compile(2, "missing"),
        compile(3, "provider"),
    ]);
    let policies = BackendTrafficPolicyStore::new().snapshot();
    let candidates = build_plan_candidates(&backends, &[7, 0, 5, 0], &snapshot, &policies, None);
    assert_eq!(candidates.len(), 3);
    for (candidate, (slot, order, weight)) in candidates.iter().zip([(0, 0, 7), (2, 1, 5), (3, 2, 0)]) {
        assert_eq!(
            (candidate.slot, candidate.order, candidate.weight),
            (slot, order, weight)
        );
        assert!(std::ptr::eq(candidate.logical.compiled(), &backends[slot]));
        assert!(candidate.model.is_none());
        if slot == 2 {
            assert_eq!(candidate.backend_key, "tenant-b/missing");
            assert!(candidate.backend.is_none());
            assert!(candidate.credential_outliers.is_empty());
        } else {
            assert_eq!(candidate.backend_key, "tenant-b/provider");
            assert!(Arc::ptr_eq(candidate.backend.as_ref().unwrap(), &runtime));
            assert_eq!(candidate.credential_outliers.len(), 1);
            assert!(candidate.credential_outliers[0].is_some());
        }
    }
}

#[test]
fn plan_candidates_allocate_only_retained_storage_for_sparse_and_full_routes() {
    use crate::ai::routing::candidate::MAX_AI_ROUTE_CANDIDATES;
    use crate::test_allocation_counter::count_allocation_stats;

    let snapshot = native_admission_store().snapshot();
    let policies = BackendTrafficPolicyStore::new().snapshot();
    let provider = compiled_ai_backend(None);
    let service = compiled_service_backend(0);
    for count in [1, MAX_AI_ROUTE_CANDIDATES] {
        let backends: Arc<[CompiledBackend]> = (0..MAX_AI_ROUTE_CANDIDATES)
            .map(|slot| {
                let backend = if slot < count { &provider } else { &service };
                compile_http_backend_fixture(
                    backend.schema().clone(),
                    "tenant-a",
                    slot,
                    Arc::new(PluginRuntime::new()),
                )
            })
            .collect();
        let weights = backends
            .iter()
            .map(|backend| backend.schema().weight.unwrap())
            .collect::<Vec<_>>();
        let build = || build_plan_candidates(&backends, &weights, &snapshot, &policies, None);
        drop(build()); // Warm the global TLS policy lookup before measuring the planner.
        let (candidates, stats) = count_allocation_stats(build);
        assert_eq!(candidates.len(), count);
        assert_eq!(candidates.capacity(), count);
        // One plan vector plus one owned key and one single-credential vector per candidate.
        assert_eq!(stats.calls, 1 + 2 * count);
        let retained = std::mem::size_of_val(candidates.as_slice())
            + candidates
                .iter()
                .map(|candidate| {
                    candidate.backend_key.len() + std::mem::size_of_val(candidate.credential_outliers.as_slice())
                })
                .sum::<usize>();
        assert_eq!(stats.requested_bytes, retained);
    }
}

#[test]
fn passthrough_disabled_paths_do_not_inspect_candidates() {
    for (rewrite, configured) in [(false, OnUnknownModel::Reject), (true, OnUnknownModel::Passthrough)] {
        let reads = std::cell::Cell::new(0);
        let candidates = std::iter::once_with(|| {
            reads.set(reads.get() + 1);
            (1, None)
        });
        assert!(!unknown_model_passthrough_allowed(rewrite, configured, candidates));
        assert_eq!(reads.get(), 0);
    }
}

#[test]
fn missing_runtime_backend_keeps_its_invalid_weight_share() {
    let declared = compiled_ai_backend(None);
    let gate_candidates = [gate_candidate(0, &declared, false).unwrap()];
    assert_eq!(invalid_weight_gate(&gate_candidates, 0), Ok(ConformanceGate::Invalid));
}

#[test]
fn constructor_contains_no_backend_membership() {
    let plugin = AiProxy::from_config(&config(), "tenant-a/plugins/#0").expect("valid plugin");
    assert_eq!(
        plugin.config.backend_selection.selection_type,
        AiBackendSelection::Weighted
    );
    assert!(plugin.quota.is_none());
}

#[test]
fn model_list_is_deterministic_public_and_requires_symbolic_wildcard_owner() {
    let public = ResolvedModel {
        canonical_name: "provider-public".to_string(),
        pricing: None,
        public: true,
    };
    let hidden = ResolvedModel {
        canonical_name: "provider-hidden".to_string(),
        pricing: None,
        public: false,
    };
    let runtime = Arc::new(RuntimeAiBackend {
        has_credential_tpm: false,
        declared_credential_count: 1,
        uid: "backend-uid".to_string(),
        provider: AiProvider::OpenAI,
        endpoint: RuntimeAiEndpoint {
            domain: "example.test".to_string(),
            port: 443,
            use_tls: true,
            sni: "example.test".to_string(),
            host: "example.test".to_string(),
            path_prefix: String::new(),
        },
        streaming: true,
        max_output_tokens: None,
        credential_pool: RuntimeAiCredentialPool {
            redis_ref: None,
            on_redis_failure: Default::default(),
            credentials: Vec::new(),
            limiter_core: Arc::new(RedisRateLimiter::new()),
        },
        models: HashMap::from([("public".to_string(), public.clone()), ("hidden".to_string(), hidden)]),
        wildcard_models: vec![
            RuntimeWildcardModel {
                pattern: "owned*".to_string(),
                prefix: "owned".to_string(),
                model: public.clone(),
            },
            RuntimeWildcardModel {
                pattern: "n*".to_string(),
                prefix: "n".to_string(),
                model: public,
            },
        ],
        canonical_models: HashSet::from(["public".to_string(), "hidden".to_string()]),
        public_model_ids: BTreeSet::from(["public".to_string(), "owned*".to_string(), "n*".to_string()]),
    });
    let routes = ModelRouteTable::compile(&[
        AiModelRoute {
            match_: AiModelRouteMatch {
                model: "virtual*".to_string(),
                headers: Vec::new(),
            },
            action: AiModelRouteAction {
                rewrite: Some("hidden".to_string()),
                candidates: None,
            },
        },
        AiModelRoute {
            match_: AiModelRouteMatch {
                model: "owned*".to_string(),
                headers: Vec::new(),
            },
            action: AiModelRouteAction {
                rewrite: None,
                candidates: None,
            },
        },
        AiModelRoute {
            match_: AiModelRouteMatch {
                model: "narrow*".to_string(),
                headers: Vec::new(),
            },
            action: AiModelRouteAction {
                rewrite: None,
                candidates: None,
            },
        },
    ])
    .unwrap();
    let visible = visible_model_ids(&routes, &[compiled_ai_backend(None)], &http::HeaderMap::new(), |key| {
        (key == "tenant-b/provider").then(|| runtime.clone())
    });
    assert_eq!(visible, vec!["owned*", "public"]);
    assert!(!visible.iter().any(|id| id == "virtual*" || id == "narrow*"));
}

#[test]
fn model_list_encoding_preserves_wire_bytes() {
    for ids in [vec![], vec!["plain", "quote\"slash\\line\n", "π", "", "owned*"]] {
        let visible = ids.iter().map(|id| (*id).to_string()).collect::<Vec<_>>();
        let data = ids
            .into_iter()
            .map(|id| {
                serde_json::json!({
                    "id": id,
                    "object": "model",
                    "created": 0,
                    "owned_by": "edgion"
                })
            })
            .collect::<Vec<_>>();
        let previous = serde_json::to_vec(&serde_json::json!({"object": "list", "data": data})).unwrap();
        assert_eq!(encode_model_list(visible).unwrap(), previous);
    }
}

#[test]
fn model_list_typed_encoding_removes_intermediate_map_allocations() {
    use crate::test_allocation_counter::count_allocation_stats;

    fn previous_encoder(visible: Vec<String>) -> serde_json::Result<Vec<u8>> {
        use serde_json::{Map, Value};

        let data = visible
            .into_iter()
            .map(|id| {
                Value::Object(Map::from_iter([
                    ("id".into(), Value::String(id)),
                    ("object".into(), Value::String("model".into())),
                    ("created".into(), Value::from(0)),
                    ("owned_by".into(), Value::String("edgion".into())),
                ]))
            })
            .collect::<Vec<_>>();
        serde_json::to_vec(&Value::Object(Map::from_iter([
            ("object".into(), Value::String("list".into())),
            ("data".into(), Value::Array(data)),
        ])))
    }

    for count in [0, 1, 16, 128] {
        let previous_input = (0..count)
            .map(|index| format!("model-{index}-quote\"-slash\\-π"))
            .collect::<Vec<_>>();
        let current_input = previous_input.clone();
        let (previous, previous_stats) = count_allocation_stats(|| previous_encoder(previous_input).unwrap());
        let (current, current_stats) = count_allocation_stats(|| encode_model_list(current_input).unwrap());
        assert_eq!(current, previous);
        assert!(current_stats.calls < previous_stats.calls);
        assert!(current_stats.requested_bytes < previous_stats.requested_bytes);
    }
}

#[test]
fn canonical_request_preserves_logical_model_and_injects_usage_once() {
    let input =
        Bytes::from_static(br#"{"model":"fast","stream":true,"stream_options":{"custom":7,"include_usage":false}}"#);
    let witness = input.clone();
    let mut request = canonical_openai_request(input, true).unwrap();
    assert_eq!(request.input_chars, 0, "metadata capture alone must not count usage");
    request.input_chars = checked_utf8_chars(&request.body).unwrap();
    assert_eq!(request.logical_model, "fast");
    assert!(request.requested_streaming);
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], "fast");
    assert_eq!(body["stream_options"]["custom"], 7);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(
        request.input_chars,
        u64::try_from(std::str::from_utf8(&request.body).unwrap().chars().count()).unwrap()
    );
    assert_ne!(request.body.as_ptr(), witness.as_ptr());
}

#[test]
fn canonical_request_reuses_nonempty_sliced_bytes_when_wire_body_is_unchanged() {
    let padded = Bytes::from_static(br#"xx{"model":"fast","stream":false}yy"#);
    let input = padded.slice(2..padded.len() - 2);
    let witness = input.clone();
    let expected_ptr = witness.as_ptr();
    let expected_len = witness.len();

    let request = canonical_openai_request(input, true).unwrap();

    assert_eq!(request.body, witness);
    assert_eq!(request.body.len(), expected_len);
    assert_eq!(request.body.as_ptr(), expected_ptr);
}

#[test]
fn canonical_request_rejects_malformed_or_unbounded_model() {
    assert!(matches!(
        canonical_openai_request(Bytes::from_static(br#"{"model":7}"#), true),
        Err(AiProxyError::MalformedBody)
    ));
    let body = format!(r#"{{"model":"{}"}}"#, "x".repeat(AI_MODEL_NAME_MAX_BYTES + 1));
    assert!(matches!(
        canonical_openai_request(Bytes::from(body.into_bytes()), true),
        Err(AiProxyError::ModelNotFound)
    ));
}

#[test]
fn canonical_request_invalid_utf8_remains_malformed_body() {
    assert!(matches!(
        canonical_openai_request(Bytes::from_static(b"{\"model\":\"fast\",\"content\":\"\xff\"}"), true),
        Err(AiProxyError::MalformedBody)
    ));
}

#[test]
fn canonical_request_replaces_only_the_logical_model_for_downgrade() {
    let mut request = canonical_openai_request(
        Bytes::from_static(br#"{"model":"premium","stream":true,"messages":[{"role":"user","content":"hello"}]}"#),
        true,
    )
    .unwrap();

    assert_eq!(request.input_chars, 0);
    request.input_chars = checked_utf8_chars(&request.body).unwrap();
    let premium_chars = request.input_chars;
    request.replace_logical_model("e").unwrap();
    let short_chars = request.input_chars;
    assert!(short_chars < premium_chars);

    request.replace_logical_model("economy-longer-than-premium").unwrap();

    assert_eq!(request.logical_model, "economy-longer-than-premium");
    assert!(request.input_chars > short_chars);
    assert_eq!(
        request.input_chars,
        u64::try_from(std::str::from_utf8(&request.body).unwrap().chars().count()).unwrap()
    );
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], "economy-longer-than-premium");
    assert_eq!(body["messages"][0]["content"], "hello");
    assert_eq!(body["stream_options"]["include_usage"], true);
}

#[test]
fn canonical_input_chars_tracks_usage_injection_and_unicode_characters() {
    let original = Bytes::copy_from_slice(r#"{"model":"fast","stream":true,"messages":[{"content":"é€"}]}"#.as_bytes());
    let mut without_injection = canonical_openai_request(original.clone(), false).unwrap();
    let mut with_injection = canonical_openai_request(original, true).unwrap();
    assert_eq!(without_injection.input_chars, 0);
    assert_eq!(with_injection.input_chars, 0);
    without_injection.input_chars = checked_utf8_chars(&without_injection.body).unwrap();
    with_injection.input_chars = checked_utf8_chars(&with_injection.body).unwrap();

    assert_eq!(
        without_injection.input_chars,
        u64::try_from(std::str::from_utf8(&without_injection.body).unwrap().chars().count()).unwrap()
    );
    assert_eq!(
        with_injection.input_chars,
        u64::try_from(std::str::from_utf8(&with_injection.body).unwrap().chars().count()).unwrap()
    );
    assert!(with_injection.input_chars > without_injection.input_chars);
}

#[test]
fn initial_candidate_errors_preserve_model_streaming_and_availability_semantics() {
    assert_eq!(
        initial_candidate_error(false, true, false, false),
        Some(("model-not-found", AiProxyError::ModelNotFound))
    );
    assert_eq!(
        initial_candidate_error(true, true, true, false),
        Some(("streaming-not-supported", AiProxyError::StreamingDisabled))
    );
    assert_eq!(initial_candidate_error(true, false, false, false), None);
    assert_eq!(initial_candidate_error(true, true, true, true), None);
}

#[test]
fn downgrade_re_resolves_models_from_captured_candidates_without_passthrough() {
    let backend = Arc::new(RuntimeAiBackend {
        has_credential_tpm: false,
        declared_credential_count: 1,
        uid: "backend-uid".to_string(),
        provider: AiProvider::OpenAI,
        endpoint: RuntimeAiEndpoint {
            domain: "example.test".to_string(),
            port: 443,
            use_tls: true,
            sni: "example.test".to_string(),
            host: "example.test".to_string(),
            path_prefix: String::new(),
        },
        streaming: true,
        max_output_tokens: None,
        credential_pool: RuntimeAiCredentialPool {
            redis_ref: None,
            on_redis_failure: Default::default(),
            credentials: Vec::new(),
            limiter_core: Arc::new(RedisRateLimiter::new()),
        },
        models: HashMap::from([
            (
                "premium".to_string(),
                ResolvedModel {
                    canonical_name: "provider-premium".to_string(),
                    pricing: None,
                    public: true,
                },
            ),
            (
                "economy".to_string(),
                ResolvedModel {
                    canonical_name: "provider-economy".to_string(),
                    pricing: None,
                    public: true,
                },
            ),
        ]),
        wildcard_models: Vec::new(),
        canonical_models: HashSet::from(["premium".to_string(), "economy".to_string()]),
        public_model_ids: BTreeSet::from(["premium".to_string(), "economy".to_string()]),
    });
    let compiled = compiled_ai_backend(None);
    let logical = crate::backends::LogicalBackendHandle::new(Arc::from(vec![compiled]), 0).unwrap();
    let mut candidates = vec![AiPlanCandidate {
        policy_ancestor_admitted: true,
        logical,
        slot: 0,
        order: 0,
        weight: 1,
        backend_key: "tenant/backend".to_string(),
        backend: Some(backend),
        model: None,
        effective_policy: None,
        backend_tls_policy: crate::backends::policy::BackendTlsPolicyLookup::Absent,
        adaptive: None,
        credential_outliers: Vec::new(),
    }];

    assert!(resolve_candidate_models(&mut candidates, "economy", true, false));
    assert_eq!(
        candidates[0].model.as_ref().map(|model| model.provider_model.as_str()),
        Some("provider-economy")
    );
    assert!(!resolve_candidate_models(&mut candidates, "unknown", true, false));
    assert!(candidates[0].model.is_none());

    // Simulate the passthrough result without adding the client-provided
    // name to the bounded backend catalog.
    candidates[0].model = Some(AiCandidateModel {
        provider_model: "client-provided".to_string(),
        pricing: None,
    });
    let adaptive = AdaptiveTelemetryStore::new();
    capture_adaptive_states(
        &adaptive,
        AiBackendSelection::Weighted,
        "route-uid",
        "rule-a",
        "client-provided",
        &mut candidates,
    );
    assert!(adaptive.is_empty());
    capture_adaptive_states(
        &adaptive,
        AiBackendSelection::LowestLatency,
        "route-uid",
        "rule-a",
        "client-provided",
        &mut candidates,
    );
    assert!(adaptive.is_empty());

    assert!(resolve_candidate_models(&mut candidates, "economy", true, false));
    adaptive.reconcile_keys(&std::collections::HashSet::from([AdaptiveTelemetryKey::new(
        "route-uid".to_string(),
        "rule-a".to_string(),
        PolicyTargetKey {
            target_kind: PolicyTargetKind::EdgionBackend,
            namespace: "tenant".to_string(),
            name: "backend".to_string(),
        },
        "economy".to_string(),
    )
    .unwrap()]));
    capture_adaptive_states(
        &adaptive,
        AiBackendSelection::LowestLatency,
        "route-uid",
        "rule-a",
        "economy",
        &mut candidates,
    );
    assert_eq!(adaptive.count(), 1);
    assert!(candidates[0].adaptive.is_some());

    let passthrough_inputs = [(1, candidates[0].backend.as_deref())];
    assert!(unknown_model_passthrough_allowed(
        false,
        OnUnknownModel::Passthrough,
        passthrough_inputs.into_iter()
    ));
    assert!(!unknown_model_passthrough_allowed(
        true,
        OnUnknownModel::Passthrough,
        passthrough_inputs.into_iter()
    ));
    assert!(!unknown_model_passthrough_allowed(
        false,
        OnUnknownModel::Reject,
        passthrough_inputs.into_iter()
    ));
    assert!(!unknown_model_passthrough_allowed(
        false,
        OnUnknownModel::Passthrough,
        [(1, None)].into_iter()
    ));
    assert!(unknown_model_passthrough_allowed(
        false,
        OnUnknownModel::Passthrough,
        [(0, None), (-1, None)].into_iter()
    ));
    assert!(unknown_model_passthrough_allowed(
        false,
        OnUnknownModel::Passthrough,
        std::iter::empty()
    ));
    for provider in [AiProvider::OpenAICompatible, AiProvider::Anthropic] {
        let runtime = candidates[0].backend.as_mut().unwrap();
        Arc::get_mut(runtime).unwrap().provider = provider;
        let (_, stats) = crate::test_allocation_counter::count_allocation_stats(|| {
            assert_eq!(
                unknown_model_passthrough_allowed(
                    false,
                    OnUnknownModel::Passthrough,
                    [(0, None), (1, Some(runtime.as_ref()))].into_iter()
                ),
                provider == AiProvider::OpenAICompatible
            );
        });
        assert_eq!(stats.calls, 0);
        assert_eq!(stats.requested_bytes, 0);
    }
}

fn unary_chat_plan() -> ReadyAiAttemptPlan {
    ReadyAiAttemptPlan {
        api: edgion_resources::resources::edgion_plugins::AiApi::OpenaiChat,
        operation: crate::ai::runtime::attempt_plan::AiOperation::ChatCompletions,
        conversion: None,
        usage_observation: edgion_resources::resources::edgion_plugins::AiUsageObservation::Provider,
        observation_unavailable: false,
        body_generation: None,
        body_is_current: false,
        continuation: false,
        request_max_output_tokens: None,
        request_body: Bytes::from_static(br#"{"prompt":"must-not-render"}"#),
        canonical_path: "/v1/chat/completions".to_string(),
        canonical_query: None,
        logical_model: "model-a".to_string(),
        requested_streaming: false,
        inject_usage_tracking: true,
        input_chars: 28,
        selection: AiBackendSelection::Weighted,
        candidates: Vec::new(),
        scheduler: AttemptScheduler::new(std::iter::empty::<std::iter::Empty<u32>>(), 0).unwrap(),
        retry_cap_initialized: true,
        backend_snapshot: AiBackendStore::new().snapshot(),
        quota: None,
        quota_status: None,
        terminate_on_over_limit: false,
    }
}

#[test]
fn plan_debug_never_renders_canonical_body() {
    let plan = unary_chat_plan();
    let rendered = format!("{plan:?}");
    assert!(!rendered.contains("must-not-render"));
    assert!(rendered.contains("request_body_bytes"));
}

#[tokio::test]
async fn guardrail_rejects_unary_chat_in_either_request_plugin_order() {
    use crate::ai::guards::semantic::Guardrail;
    use crate::plugins::http::common::outbound::client::PreparedManagedHttp;
    use crate::plugins::runtime::traits::ai_session::{AiSessionCapability, MockAiSessionCapability};
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use edgion_resources::resources::refs::plugin_fields::PreparedPluginReferences;

    let owner: edgion_resources::EdgionPlugins = serde_json::from_value(serde_json::json!({
        "metadata": {"name":"guard","namespace":"tenant"},
        "spec": {"requestPlugins":[{"type":"Guardrail","config":{
            "target":{"url":"https://guard.example"},"request":{"path":{"template":"/decision"}},"failOpen":true
        }}]}
    }))
    .unwrap();
    let prepared = PreparedPluginReferences::from_plugins(&owner);
    let binding = prepared.bind(&owner).unwrap();
    let entry = binding.request_entries().next().unwrap();
    let field = entry.managed_http_config().unwrap().unwrap();
    let defaults = edgion_common::link_sys_core::outbound_tls::GlobalOutboundTlsSnapshot::from_configs([]);
    let input = PreparedManagedHttp::new(&field, &defaults).unwrap();
    let (guard, _) = Guardrail::create_attached(&input, "guard".to_owned()).unwrap();
    let proxy = AiProxy::from_config(&config(), "proxy").unwrap();
    let store = AiBackendStore::new();
    for guard_first in [false, true] {
        for body in [br#"{"model":"m"}"#.as_slice(), br#"{"model":"m","stream":false}"#] {
            let mut ctx = crate::EdgionHttpContext::new();
            ctx.route_unit = Some(native_admission_route());
            let mut session = MockPluginSession::new();
            let mut log = PluginLog::new("admission");
            if guard_first {
                ctx.ensure_ai_state().semantic_guard_claimed = true;
                session.expect_get_method().return_const("POST".to_string());
                session
                    .expect_get_path()
                    .return_const("/v1/chat/completions".to_string());
                session.expect_declares_body().return_const(Some(true));
                session
                    .expect_read_request_body()
                    .once()
                    .returning(move |_| Ok(Bytes::from_static(body)));
                let mut ai = MockAiSessionCapability::new();
                ai.expect_capture_ai_client_api().once().return_const(true);
                session
                    .expect_ai()
                    .return_var(Box::new(ai) as Box<dyn AiSessionCapability>);
            } else {
                let mut plan = unary_chat_plan();
                plan.requested_streaming = canonical_openai_request(Bytes::from_static(body), true)
                    .unwrap()
                    .requested_streaming;
                assert!(ctx.try_set_ai_attempt_plan(AiAttemptPlan::Ready(plan)));
            }
            session.expect_ctx().return_const(ctx);
            session
                .expect_set_response_header()
                .withf(|name, value| name == "content-type" && value == "application/json")
                .once()
                .returning(|_, _| Ok(()));
            let result = if guard_first {
                proxy
                    .run_request_with_store_and_entropy(&store, 0, &mut session, &mut log)
                    .await
            } else {
                guard.run_request(&mut session, &mut log).await
            };
            let PluginRunningResult::ErrResponse {
                status,
                body: Some(body),
            } = result
            else {
                panic!("unary Chat admission must return a local error");
            };
            assert_eq!(status, 400);
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
                "unsupported_parameter"
            );
        }
    }
}

#[test]
fn captured_backend_skew_cannot_hide_unresolved_tpm_or_provider_changes() {
    use edgion_resources::resources::edgion_backend::EdgionBackend;
    use k8s_openapi::ByteString;
    let store = AiBackendStore::new();
    let mut declared: EdgionBackend = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"provider","namespace":"tenant-b"},
        "spec":{"ai":{"provider":"OpenAICompatible","endpoint":"https://provider.example.com","credentialPool":{"credentials":[{"name":"usable","secretRef":{"name":"key"}}]},"models":[{"name":"model"}],"defaults":{"maxOutputTokens":64}}}
    })).unwrap();
    declared.spec.ai.credential_pool.credentials[0].credential.secret = Some(k8s_openapi::api::core::v1::Secret {
        metadata: kube::api::ObjectMeta {
            name: Some("key".into()),
            namespace: Some("tenant-b".into()),
            ..Default::default()
        },
        data: Some(std::collections::BTreeMap::from([(
            "api-key".to_string(),
            ByteString(b"usable-key".to_vec()),
        )])),
        ..Default::default()
    });
    store.full_set(&HashMap::from([(
        "tenant-b/provider".to_string(),
        Arc::new(declared.clone()),
    )]));
    let before = store.snapshot();
    assert!(before.get_by_key("tenant-b/provider").is_some());
    let mut config = config();
    config.usage_observation = AiUsageObservation::Off;
    config.inject_usage_tracking = false;
    let backend = compiled_ai_backend(None);
    assert!(captured_backend_contract_valid(
        &config,
        std::slice::from_ref(&backend),
        &before
    ));
    let mut missing = declared.spec.ai.credential_pool.credentials[0].clone();
    missing.name = "missing-tpm".into();
    missing.weight = 1;
    missing.credential.secret = None;
    missing.limits = Some(edgion_resources::resources::edgion_backend::AiCredentialLimits {
        requests_per_minute: None,
        tokens_per_minute: Some(1000),
    });
    declared.spec.ai.credential_pool.redis_ref = Some("tenant-b/accounting".into());
    declared.spec.ai.credential_pool.credentials.push(missing);
    store.full_set(&HashMap::from([(
        "tenant-b/provider".to_string(),
        Arc::new(declared.clone()),
    )]));
    let current = store.snapshot();
    assert!(current.get_by_key("tenant-b/provider").is_some());
    assert!(captured_backend_contract_valid(
        &config,
        std::slice::from_ref(&backend),
        &before
    ));
    assert!(!captured_backend_contract_valid(
        &config,
        std::slice::from_ref(&backend),
        &current
    ));
    config.usage_observation = AiUsageObservation::Provider;
    assert!(captured_backend_contract_valid(
        &config,
        std::slice::from_ref(&backend),
        &current
    ));
    declared.spec.ai.provider = AiProvider::Anthropic;
    declared.spec.ai.endpoint = None;
    store.full_set(&HashMap::from([("tenant-b/provider".to_string(), Arc::new(declared))]));
    let current = store.snapshot();
    assert!(!captured_backend_contract_valid(
        &config,
        std::slice::from_ref(&backend),
        &current
    ));
    let mut schema = backend.schema().clone();
    schema.weight = Some(0);
    let zero = crate::routes::http::match_unit::compile_http_backend_fixture(
        schema,
        "tenant-b",
        backend.slot(),
        Arc::new(PluginRuntime::new()),
    );
    assert!(captured_backend_contract_valid(
        &config,
        std::slice::from_ref(&zero),
        &current
    ));
    config.model_routes = serde_json::from_value(serde_json::json!([{"match":{"model":"virtual"},"action":{"candidates":[{"backend":{"group":"edgion.io","kind":"EdgionBackend","namespace":"tenant-b","name":"provider","occurrence":0},"weight":1}]}}])).unwrap();
    assert!(!captured_backend_contract_valid(&config, &[zero], &current));
}

#[test]
fn responses_continuation_uses_raw_slots_and_bindings_before_filtering() {
    use edgion_resources::resources::edgion_backend::EdgionBackend;
    let mut declared: EdgionBackend = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"provider","namespace":"tenant-b"},
        "spec":{"ai":{"provider":"OpenAI","endpoint":"https://provider.example.com","credentialPool":{"credentials":[{"name":"usable","secretRef":{"name":"key"}}]},"models":[{"name":"model","aliases":["alias"]}]}}
    })).unwrap();
    declared.spec.ai.credential_pool.credentials[0].credential.secret = Some(k8s_openapi::api::core::v1::Secret {
        metadata: kube::api::ObjectMeta {
            name: Some("key".into()),
            namespace: Some("tenant-b".into()),
            ..Default::default()
        },
        data: Some(std::collections::BTreeMap::from([(
            "api-key".into(),
            k8s_openapi::ByteString(b"fixed-test-key".to_vec()),
        )])),
        ..Default::default()
    });
    let store = AiBackendStore::new();
    let publish =
        |resource: EdgionBackend| store.full_set(&HashMap::from([("tenant-b/provider".into(), Arc::new(resource))]));
    publish(declared.clone());
    let mut cfg = config();
    cfg.api = AiApi::OpenaiResponses;
    cfg.inject_usage_tracking = false;
    let backend = compiled_ai_backend(None);
    assert_eq!(
        validate_continuation(&cfg, std::slice::from_ref(&backend), &store.snapshot(), "model"),
        Ok(())
    );
    assert_eq!(
        validate_continuation(&cfg, std::slice::from_ref(&backend), &store.snapshot(), "alias"),
        Err(AiProxyError::UnsupportedParameter)
    );
    assert_eq!(
        validate_continuation(
            &cfg,
            &[backend.clone(), compiled_service_backend(0)],
            &store.snapshot(),
            "model"
        ),
        Err(AiProxyError::UnsupportedParameter)
    );
    let mut schema = backend.schema().clone();
    schema.weight = Some(0);
    let duplicate = crate::routes::http::match_unit::compile_http_backend_fixture(
        schema,
        "tenant-b",
        backend.slot(),
        Arc::new(PluginRuntime::new()),
    );
    assert_eq!(
        validate_continuation(&cfg, &[backend.clone(), duplicate], &store.snapshot(), "model"),
        Err(AiProxyError::UnsupportedParameter)
    );
    let mut missing = declared.spec.ai.credential_pool.credentials[0].clone();
    missing.name = "unresolved".into();
    missing.credential.secret_ref.name = "missing".into();
    missing.credential.secret = None;
    declared.spec.ai.credential_pool.credentials.push(missing);
    publish(declared);
    assert_eq!(
        store
            .snapshot()
            .get_by_key("tenant-b/provider")
            .unwrap()
            .declared_credential_count,
        2
    );
    assert_eq!(
        validate_continuation(&cfg, &[backend], &store.snapshot(), "model"),
        Err(AiProxyError::UnsupportedParameter)
    );
}

#[test]
fn canonical_responses_invalid_utf8_is_a_client_error_before_model_or_observation() {
    for body in [
        b"{\"model\":\"m\",\"input\":\"\xff\"}".as_slice(),
        b"{\"model\":\"alias\",\"extension\":{\"nested\":[\"\xff\"]}}",
    ] {
        assert!(matches!(
            canonical_responses_request(Bytes::copy_from_slice(body)),
            Err(AiProxyError::MalformedBody)
        ));
    }
}

fn native_admission_route() -> Arc<crate::routes::http::match_unit::HttpRouteRuleUnit> {
    use crate::routes::http::match_unit::{HttpRouteRuleUnit, MatchSpecificity};
    use crate::{MatchInfo, Rsc};
    use edgion_resources::{HTTPRouteMatch, HTTPRouteRule};
    Arc::new(HttpRouteRuleUnit {
        delegate: None,
        filter_mask: 0,
        session_persistence_ttl_secs: None,
        resource_key: "tenant-a/native-route".into(),
        matched_info: MatchInfo {
            rsc: Rsc::new("HTTPRoute", "tenant-a", "native-route"),
            rule_id: 0,
            match_id: 0,
            sv: 0,
            m: HTTPRouteMatch {
                path: None,
                headers: None,
                query_params: None,
                method: None,
            },
            labels_meta: None,
            annotations_meta: None,
        },
        rule: Arc::new(
            serde_json::from_value::<HTTPRouteRule>(serde_json::json!({
                "resolvedTerminalRouteUid": "native-route-uid",
                "resolvedTerminalRuleIdentity": "name:native"
            }))
            .unwrap(),
        ),
        route: None,
        path_regex: None,
        listener_grants: None,
        compiled_header_regexes: vec![],
        compiled_query_regexes: vec![],
        has_query_matchers: false,
        specificity: MatchSpecificity {
            has_method: false,
            header_count: 0,
            query_count: 0,
            creation_ts_ms: 0,
            route_key: "tenant-a/native-route".into(),
            rule_index: 0,
            match_index: 0,
        },
        metric_handles: Arc::new(crate::observe::metrics::route_handles::RouteMetricHandles::empty()),
        plugin_runtime: Arc::new(PluginRuntime::new()),
        backends: Arc::from(vec![compiled_ai_backend(None)]),
        backend_finder: Arc::new(crate::lb::BackendSelector::new(vec![], vec![])),
    })
}

fn native_admission_store() -> AiBackendStore {
    use edgion_resources::resources::edgion_backend::EdgionBackend;
    let mut declared: EdgionBackend = serde_json::from_value(serde_json::json!({
        "metadata":{"name":"provider","namespace":"tenant-b"},
        "spec":{"ai":{"provider":"Anthropic","endpoint":"https://provider.example.com","credentialPool":{"credentials":[{"name":"key","secretRef":{"name":"key"}}]},"models":[{"name":"m","aliases":["alias"]}]}}
    })).unwrap();
    declared.spec.ai.credential_pool.credentials[0].credential.secret = Some(k8s_openapi::api::core::v1::Secret {
        metadata: kube::api::ObjectMeta {
            name: Some("key".into()),
            namespace: Some("tenant-b".into()),
            ..Default::default()
        },
        data: Some(std::collections::BTreeMap::from([(
            "api-key".into(),
            k8s_openapi::ByteString(b"native-fixture-key".to_vec()),
        )])),
        ..Default::default()
    });
    let store = AiBackendStore::new();
    store.full_set(&HashMap::from([("tenant-b/provider".into(), Arc::new(declared))]));
    store
}

#[tokio::test]
async fn messages_invalid_utf8_is_fixed_400_before_request_plan_independent_of_policy() {
    use crate::plugins::runtime::traits::ai_session::{AiSessionCapability, MockAiSessionCapability};
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::EdgionHttpContext;
    let store = native_admission_store();
    let runtime = store.snapshot().get_by_key("tenant-b/provider").unwrap();
    assert_eq!(runtime.provider, AiProvider::Anthropic);
    assert_eq!(runtime.resolve_model("m").unwrap().canonical_name, "m");
    assert_eq!(runtime.resolve_model("alias").unwrap().canonical_name, "m");
    let route = native_admission_route();
    for observation in [AiUsageObservation::Off, AiUsageObservation::Provider] {
        for selection in [AiBackendSelection::Weighted, AiBackendSelection::CostWeighted] {
            for model in ["m", "alias"] {
                for extension in [
                    "\"extension\":\"INVALID\"",
                    "\"extension\":{\"nested\":[\"INVALID\"]}",
                    "\"messages\":[{\"content\":\"INVALID\"}]",
                ] {
                    let mut cfg = config();
                    cfg.api = AiApi::AnthropicMessages;
                    cfg.usage_observation = observation;
                    cfg.backend_selection.selection_type = selection;
                    cfg.inject_usage_tracking = false;
                    let proxy = AiProxy::from_config(&cfg, "test/native/#0").unwrap();
                    let mut body = format!(r#"{{"model":"{model}","max_tokens":1,{extension}}}"#).into_bytes();
                    let invalid = body.windows(7).position(|bytes| bytes == b"INVALID").unwrap();
                    body.splice(invalid..invalid + 7, [0xff]);
                    let body = Bytes::from(body);
                    let mut ctx = EdgionHttpContext::new();
                    ctx.route_unit = Some(route.clone());
                    // The renderer reads the same client API captured at request entry.
                    assert!(ctx.capture_ai_client_api(AiApi::AnthropicMessages));
                    let mut session = MockPluginSession::new();
                    session.expect_ctx().return_const(ctx);
                    session.expect_get_method().return_const("POST".to_string());
                    session.expect_get_path().return_const("/v1/messages".to_string());
                    session.expect_declares_body().return_const(Some(true));
                    session
                        .expect_read_request_body()
                        .times(1)
                        .returning(move |_| Ok(body.clone()));
                    session
                        .expect_set_response_header()
                        .withf(|name, value| name == "content-type" && value == "application/json")
                        .times(1)
                        .returning(|_, _| Ok(()));
                    let mut ai = MockAiSessionCapability::new();
                    ai.expect_capture_ai_client_api()
                        .with(mockall::predicate::eq(AiApi::AnthropicMessages))
                        .times(1)
                        .return_const(true);
                    ai.expect_set_ai_attempt_plan().never();
                    session
                        .expect_ai()
                        .return_var(Box::new(ai) as Box<dyn AiSessionCapability>);
                    let mut log = PluginLog::new("AiProxy");
                    let result = proxy
                        .run_request_with_store_and_entropy(&store, 0, &mut session, &mut log)
                        .await;
                    let PluginRunningResult::ErrResponse { status, body } = result else {
                        panic!("invalid native body must reject locally")
                    };
                    assert_eq!(status, 400);
                    assert_eq!(
                        serde_json::from_slice::<Value>(&body.unwrap()).unwrap(),
                        serde_json::json!({"type":"error","error":{"type":"invalid_request_error","message":"The request body must be a valid JSON object."}})
                    );
                    assert!(!session.ctx().has_ai_attempt_plan());
                    let state = session.ctx().ai_state().unwrap();
                    assert!(state.request.is_none());
                    assert!(!state.attempt_runtime.ever_dispatched());
                    assert!(state.attempt_runtime.attempts().is_empty());
                }
            }
        }
    }
}

#[test]
fn canonical_messages_preserves_sliced_native_multibyte_bytes() {
    let padded = Bytes::copy_from_slice(r#"xx {"model":"m","max_tokens":1,"extension":"é€"} yy"#.as_bytes());
    let body = padded.slice(2..padded.len() - 2);
    let witness = body.clone();
    let canonical = canonical_messages_request(body).unwrap();
    assert_eq!(canonical.body.as_ptr(), witness.as_ptr());
    assert_eq!(canonical.body.len(), witness.len());
    assert_eq!(canonical.body, witness);
}

#[tokio::test]
async fn long_messages_require_state_binding_and_optional_accounting_at_admission() {
    use crate::plugins::runtime::traits::ai_session::{AiSessionCapability, MockAiSessionCapability};
    use crate::plugins::runtime::traits::session::MockPluginSession;
    use crate::EdgionHttpContext;

    let store = native_admission_store();
    let route = native_admission_route();
    let turns = r#"{"role":"user","content":"q"},{"role":"assistant","content":"a"},"#.repeat(2048);
    for (model, selection, admit) in [
        ("m", AiBackendSelection::Weighted, true),
        ("alias", AiBackendSelection::Weighted, false),
        ("m", AiBackendSelection::LowestUsage, false),
    ] {
        let body = Bytes::from(format!(
            r#"{{"model":"{model}","max_tokens":1,"messages":[{turns}{{"role":"user","content":"q"}}]}}"#
        ));
        let mut cfg = config();
        cfg.api = AiApi::AnthropicMessages;
        cfg.inject_usage_tracking = false;
        cfg.backend_selection.selection_type = selection;
        let proxy = AiProxy::from_config(&cfg, "test/native/#0").unwrap();
        let mut ctx = EdgionHttpContext::new();
        ctx.route_unit = Some(route.clone());
        assert!(ctx.capture_ai_client_api(AiApi::AnthropicMessages));
        let mut session = MockPluginSession::new();
        session.expect_ctx().return_const(ctx);
        session.expect_get_method().return_const("POST".to_string());
        session.expect_get_path().return_const("/v1/messages".to_string());
        session.expect_declares_body().return_const(Some(true));
        session.expect_read_request_body().once().return_once({
            let body = body.clone();
            move |_| Ok(body)
        });
        session.expect_request_header_map().return_const(http::HeaderMap::new());
        let mut ai = MockAiSessionCapability::new();
        ai.expect_capture_ai_client_api().once().return_const(true);
        if admit {
            session.expect_get_query().once().return_const(None);
            ai.expect_set_ai_attempt_plan().once().return_once(move |plan| {
                let AiAttemptPlan::Ready(plan) = plan else {
                    panic!("eligible long Messages request must receive a ready plan")
                };
                assert!(plan.continuation);
                assert!(plan.observation_unavailable);
                assert_eq!(plan.request_body, body);
                true
            });
        } else {
            ai.expect_set_ai_attempt_plan().never();
            session.expect_set_response_header().once().returning(|_, _| Ok(()));
        }
        session
            .expect_ai()
            .return_var(Box::new(ai) as Box<dyn AiSessionCapability>);
        let result = proxy
            .run_request_with_store_and_entropy(&store, 0, &mut session, &mut PluginLog::new("AiProxy"))
            .await;
        if admit {
            assert!(matches!(result, PluginRunningResult::GoodNext));
        } else {
            let PluginRunningResult::ErrResponse { status, body } = result else {
                panic!("incompatible long Messages request must reject before dispatch")
            };
            assert_eq!(status, 400);
            assert_eq!(
                serde_json::from_slice::<Value>(&body.unwrap()).unwrap()["error"]["message"],
                AiProxyError::UnsupportedParameter.fields().1
            );
        }
    }
}

#[test]
fn canonical_chat_usage_gate_preserves_ungated_preparation() {
    for stream in [
        "",
        r#", "stream":false"#,
        r#", "stream":null"#,
        r#", "stream":0"#,
        r#", "stream":"true""#,
        r#", "stream":[]"#,
        r#", "stream":true"#,
        r#", "stream":true,"stream":false"#,
    ] {
        for options in [
            "",
            r#", "stream_options":null"#,
            r#", "stream_options":[]"#,
            r#", "stream_options":{}"#,
            r#", "stream_options":{"include_usage":true}"#,
            r#", "stream_options":{"include_usage":false,"custom":7}"#,
            r#", "stream_options":{"include_usage":"true"}"#,
            r#", "stream_options":{"include_usage":true,"include_usage":false}"#,
        ] {
            let body = Bytes::from(format!(
                r#" {{ "model":"model","max_tokens":3{stream}{options},"opaque":{{"text":"é€"}} }} "#
            ));
            for enabled in [false, true] {
                // The reference deliberately retains the original unconditional second parse.
                let previous = (|| {
                    let metadata = request::metadata(&body)?;
                    let changed = if enabled { request::inject_usage(&body)? } else { None };
                    let mutated = changed.is_some();
                    Ok::<_, AiProxyError>((
                        changed.unwrap_or_else(|| body.clone()),
                        metadata.model,
                        metadata.streaming,
                        metadata.output_bound,
                        mutated,
                    ))
                })();
                let current = canonical_openai_request(body.clone(), enabled).map(|prepared| {
                    if !prepared.mutated {
                        assert_eq!(prepared.body.as_ptr(), body.as_ptr());
                    }
                    (
                        prepared.body,
                        prepared.logical_model,
                        prepared.requested_streaming,
                        prepared.output_bound,
                        prepared.mutated,
                    )
                });
                assert_eq!(
                    current, previous,
                    "stream={stream}, options={options}, enabled={enabled}"
                );
            }
        }
    }
}

#[test]
fn canonical_chat_preparation_preserves_metadata_error_precedence() {
    for model in [
        String::new(),
        r#""model":"","#.to_owned(),
        format!(r#""model":"{}","#, "x".repeat(AI_MODEL_NAME_MAX_BYTES + 1)),
    ] {
        let body = Bytes::from(format!(r#"{{{model}"stream":true,"stream_options":null}}"#));
        assert!(matches!(
            canonical_openai_request(body, true),
            Err(AiProxyError::ModelNotFound)
        ));
    }
}

#[test]
fn canonical_streaming_usage_patch_uses_sliced_body_offsets() {
    let padded = Bytes::from_static(
        br#"xx {"model":"m","stream":true,"stream_options":{"include_usage":false},"opaque":[1,2]} yy"#,
    );
    let body = padded.slice(2..padded.len() - 2);
    let prepared = canonical_openai_request(body, true).unwrap();
    assert!(prepared.requested_streaming);
    assert!(prepared.mutated);
    assert_eq!(
        prepared.body.as_ref(),
        br#" {"model":"m","stream":true,"stream_options":{"include_usage":true},"opaque":[1,2]} "#
    );
}
