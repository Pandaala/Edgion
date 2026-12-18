use super::*;
use crate::conf_mgr::sync_runtime::workqueue::TriggerChain;
use crate::conf_mgr::ControllerRuntime;
use edgion_resources::resources::backend_tls_policy::{
    BackendTLSPolicySpec, BackendTLSPolicyTargetRef, BackendTLSPolicyValidation, WellKnownCACertificates,
};
use edgion_resources::ResourceKind;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;
use kube::api::ObjectMeta;
use std::sync::Arc;

// -------- should_requeue_siblings (pure decision) --------

#[test]
fn should_requeue_when_target_set_changes() {
    assert!(should_requeue_siblings(
        &["ns/svc-a".to_string()],
        &["ns/svc-b".to_string()],
        Some(dt("2024-01-01T00:00:00+00:00")),
        Some(dt("2024-01-01T00:00:00+00:00")),
    ));
}

#[test]
fn should_requeue_when_timestamp_changes_with_same_targets() {
    // BTP delete+recreated within one PollWatcher tick — same name and
    // targets, but a new creation_timestamp must trigger sibling re-evaluation.
    let targets = ["ns/my-svc".to_string()];
    assert!(should_requeue_siblings(
        &targets,
        &targets,
        Some(dt("2024-01-01T00:00:00+00:00")),
        Some(dt("2024-06-01T00:00:00+00:00")),
    ));
}

#[test]
fn should_not_requeue_on_noop_update() {
    // Steady state: identical targets, identical timestamp (e.g. a
    // resourceVersion bump from a status write). Skipping requeue is
    // what prevents the A→B→A→B ping-pong between conflicting policies.
    let targets = ["ns/my-svc".to_string()];
    assert!(!should_requeue_siblings(
        &targets,
        &targets,
        Some(dt("2024-01-01T00:00:00+00:00")),
        Some(dt("2024-01-01T00:00:00+00:00")),
    ));
}

#[test]
fn should_requeue_when_old_timestamp_was_missing() {
    // First registration after a controller restart: old timestamp is
    // None, new timestamp is Some. Treat as a precedence-relevant change.
    let targets = ["ns/my-svc".to_string()];
    assert!(should_requeue_siblings(
        &targets,
        &targets,
        None,
        Some(dt("2024-01-01T00:00:00+00:00")),
    ));
}

// -------- parse_policy delete+recreate path (state-level) --------

fn make_ctx() -> (HandlerContext, Arc<ControllerRuntime>) {
    let runtime = Arc::new(ControllerRuntime::default());
    let ctx = HandlerContext::new(None, None, TriggerChain::default(), 5, 20, runtime.clone());
    (ctx, runtime)
}

/// Parse an RFC3339 literal into the `Timestamp` the precedence store holds.
fn dt(s: &str) -> Timestamp {
    s.parse().expect("valid RFC3339")
}

fn make_btp(ns: &str, name: &str, target_svc: &str, creation_ts: &str) -> BackendTLSPolicy {
    let ts: Timestamp = creation_ts.parse().expect("valid RFC3339 timestamp in test");
    BackendTLSPolicy {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(ns.to_string()),
            creation_timestamp: Some(Time(ts)),
            ..Default::default()
        },
        spec: BackendTLSPolicySpec {
            prepared_ancestor_admission: Some(edgion_resources::resources::common::policy_ancestor_admission::PreparedPolicyAncestorAdmission::Unrestricted),
            prepared_precedence: None,
            current_status: None,
            target_refs: vec![BackendTLSPolicyTargetRef {
                group: "".to_string(),
                kind: "Service".to_string(),
                name: target_svc.to_string(),
                section_name: None,
            }],
            validation: BackendTLSPolicyValidation {
                ca_certificate_refs: None,
                hostname: "backend.example.com".to_string(),
                subject_alt_names: None,
                well_known_ca_certificates: Some(WellKnownCACertificates::System),
            },
            options: None,
            resolved_target_class: None,
            resolved_ca_certificates: None,
            resolved_client_certificate: None,
            use_system_ca: false,
        },
        status: None,
    }
}

fn install_backend_processor(
    runtime: &Arc<ControllerRuntime>,
    backend: EdgionBackend,
) -> (
    Arc<crate::conf_mgr::sync_runtime::resource_processor::ResourceProcessor<EdgionBackend>>,
    Arc<crate::conf_mgr::sync_runtime::resource_processor::LocalRawStore<EdgionBackend>>,
) {
    use crate::conf_mgr::sync_runtime::resource_processor::handlers::EdgionBackendHandler;
    use crate::conf_mgr::sync_runtime::resource_processor::ResourceProcessor;

    let processor = Arc::new(ResourceProcessor::<EdgionBackend>::new(
        "EdgionBackend",
        16,
        Arc::new(EdgionBackendHandler::new()),
        runtime.clone(),
    ));
    let key = format!(
        "{}/{}",
        backend.metadata.namespace.as_deref().unwrap_or("default"),
        backend.metadata.name.as_deref().unwrap_or_default()
    );
    let raw = Arc::new(crate::conf_mgr::sync_runtime::resource_processor::LocalRawStore::new());
    raw.upsert(key, Arc::new(backend.clone()));
    processor.set_raw_store(raw.clone());
    processor.save(backend, None);
    runtime.processor_registry.register(processor.clone());
    (processor, raw)
}

#[tokio::test]
async fn ai_target_publishes_typed_marker_and_dependency() {
    let (ctx, runtime) = make_ctx();
    let backend: EdgionBackend = serde_json::from_value(serde_json::json!({
        "apiVersion": "edgion.io/v1",
        "kind": "EdgionBackend",
        "metadata": {"name": "models", "namespace": "ns"},
        "spec": {"ai": {
            "provider": "OpenAI",
            "credentialPool": {"credentials": [{
                "name": "primary", "secretRef": {"name": "provider-key"}
            }]},
            "models": [{"name": "model-a"}]
        }}
    }))
    .unwrap();
    install_backend_processor(&runtime, backend);
    let handler = BackendTlsPolicyHandler::default();
    let mut policy = make_btp("ns", "ai-tls", "models", "2026-01-01T00:00:00+00:00");
    policy.spec.target_refs[0].group = "edgion.io".to_string();
    policy.spec.target_refs[0].kind = "EdgionBackend".to_string();

    let ProcessResult::Continue(parsed) = handler.parse_policy(policy, &ctx).await else {
        panic!("policy should continue");
    };
    assert_eq!(parsed.spec.resolved_target_class, Some(ResolvedPolicyTargetClass::Ai));
    let target = parsed.spec.target_refs[0].canonical_key("ns").unwrap();
    assert_eq!(
        runtime.backend_ref_mgr.get_dependencies("BackendTLSPolicy/ns/ai-tls"),
        vec![target.to_string()]
    );
    assert_eq!(
        runtime
            .backend_tls_policy
            .target_mgr()
            .get_dependencies("BackendTLSPolicy/ns/ai-tls"),
        vec![target.to_string()]
    );
}

#[test]
fn ai_target_rejects_section_and_wrong_variant_identity() {
    let (ctx, _) = make_ctx();
    let handler = BackendTlsPolicyHandler::default();
    let mut policy = make_btp("ns", "ai-tls", "models", "2026-01-01T00:00:00+00:00");
    policy.spec.target_refs[0].group = "edgion.io".to_string();
    policy.spec.target_refs[0].kind = "EdgionBackend".to_string();
    policy.spec.target_refs[0].section_name = Some("unused".to_string());
    assert!(handler
        .validate(&policy, &ctx)
        .iter()
        .any(|error| error.contains("sectionName is not supported")));

    policy.spec.target_refs[0].section_name = None;
    policy.spec.target_refs[0].group = "example.io".to_string();
    assert!(handler
        .validate(&policy, &ctx)
        .iter()
        .any(|error| error == "unsupported reference target"));
}

#[test]
fn duplicate_direct_targets_are_rejected() {
    let (ctx, _) = make_ctx();
    let handler = BackendTlsPolicyHandler::default();
    let mut policy = make_btp("ns", "tls", "svc", "2026-01-01T00:00:00+00:00");
    policy.spec.validation.well_known_ca_certificates = None;
    policy.spec.validation.ca_certificate_refs = Some(vec![BackendTLSPolicyCACertificateRef {
        group: String::new(),
        kind: "Secret".to_string(),
        name: "ca".to_string(),
    }]);
    policy.spec.target_refs.push(policy.spec.target_refs[0].clone());
    let errors = handler.validate(&policy, &ctx);
    assert!(errors.iter().any(|error| error.contains("exactly one")));
}

#[tokio::test]
async fn unsupported_well_known_ca_gets_invalid_status_and_no_runtime_target() {
    let (ctx, runtime) = make_ctx();
    let handler = BackendTlsPolicyHandler::default();
    runtime.service_ref_mgr.seed_forwarding(
        "ns/svc".to_string(),
        ResourceRef::new(ResourceKind::HTTPRoute, Some("ns".to_string()), "route".to_string()),
    );
    runtime.gateway_route_index.update_route(
        ResourceKind::HTTPRoute,
        "ns/route",
        &[ParentReference {
            group: Some("gateway.networking.k8s.io".to_string()),
            kind: Some("Gateway".to_string()),
            namespace: Some("ns".to_string()),
            name: "gateway".to_string(),
            section_name: None,
            port: None,
        }],
        "ns",
    );
    let mut policy = make_btp("ns", "tls", "svc", "2026-01-01T00:00:00+00:00");
    policy.spec.validation.well_known_ca_certificates =
        Some(WellKnownCACertificates::Other("example.com/Custom".to_string()));
    let errors = handler.validate(&policy, &ctx);
    assert!(errors.iter().any(|error| error.contains("only System")));
    let ProcessResult::Continue(mut rejected) = handler.parse(policy, &ctx).await else {
        panic!("unsupported CA name must remain available for status");
    };
    assert!(!rejected.spec.use_system_ca);
    assert!(rejected.spec.resolved_target_class.is_none());
    handler.update_status(&mut rejected, &ctx, &errors);
    assert!(rejected.status.as_ref().unwrap().ancestors.iter().any(|ancestor| {
        ancestor.conditions.iter().any(|condition| {
            condition.type_ == "Accepted" && condition.status == "False" && condition.message.contains("only System")
        })
    }));

    rejected.spec.validation.well_known_ca_certificates = Some(WellKnownCACertificates::System);
    let errors = handler.validate(&rejected, &ctx);
    assert!(errors.is_empty());
    let ProcessResult::Continue(mut corrected) = handler.parse(rejected, &ctx).await else {
        panic!("corrected CA name must parse");
    };
    assert!(corrected.spec.use_system_ca);
    handler.update_status(&mut corrected, &ctx, &errors);
    assert!(corrected.status.as_ref().unwrap().ancestors.iter().any(|ancestor| {
        ancestor
            .conditions
            .iter()
            .any(|condition| condition.type_ == "Accepted" && condition.status == "True")
    }));
}

#[test]
fn status_rebuild_preserves_foreign_controller_ancestors() {
    let (ctx, _) = make_ctx();
    let handler = BackendTlsPolicyHandler::default();
    let mut policy = make_btp("ns", "tls", "svc", "2026-01-01T00:00:00+00:00");
    let foreign = PolicyAncestorStatus {
        ancestor_ref: ParentReference {
            group: Some("gateway.networking.k8s.io".to_string()),
            kind: Some("Gateway".to_string()),
            namespace: Some("ns".to_string()),
            name: "foreign".to_string(),
            section_name: None,
            port: None,
        },
        controller_name: "example.io/other-controller".to_string(),
        conditions: Vec::new(),
    };
    policy.status = Some(BackendTLSPolicyStatus {
        ancestors: vec![foreign.clone()],
    });

    handler.update_status(&mut policy, &ctx, &[]);

    assert!(policy
        .status
        .unwrap()
        .ancestors
        .iter()
        .any(|ancestor| ancestor.controller_name == foreign.controller_name));
}

/// Regression test for the precedence-staleness bug.
///
/// Setup: two BTPs (winner, sibling) both target the same Service.
/// `winner` has the older creation_timestamp, so it wins; `sibling` is
/// `Conflicted`.
///
/// Then `winner` is delete+recreated within one PollWatcher tick — same
/// name, same targets, but a NEWER creation_timestamp than `sibling`.
/// After processing, `sibling` should now win, and `parse_policy` must
/// have observed the precedence flip via the `should_requeue_siblings`
/// helper so siblings get requeued.
///
/// Without the fix, the timestamp-only change is ignored and `sibling`
/// keeps a stale `Conflicted` status until the next unrelated event.
///
/// Scope: this asserts on the **state-level outcome** (precedence in the
/// `BackendTLSPolicyState` flips correctly).  It does not directly observe
/// `ctx.requeue` invocation, because the test runtime has no processor
/// registered for `BackendTLSPolicy` (so requeue is a no-op log).  The
/// `should_requeue_siblings` helper is independently covered by the four
/// pure-decision tests above.
#[tokio::test]
async fn parse_policy_requeues_siblings_when_winner_replaced_with_newer_timestamp() {
    let (ctx, runtime) = make_ctx();
    let handler = BackendTlsPolicyHandler::default();

    // 1. Initial state: winner is OLDER, sibling is YOUNGER.
    let winner = make_btp("ns", "winner", "my-svc", "2024-01-01T00:00:00+00:00");
    let sibling = make_btp("ns", "sibling", "my-svc", "2024-06-01T00:00:00+00:00");

    let _ = handler.parse_policy(winner, &ctx).await;
    let _ = handler.parse_policy(sibling, &ctx).await;

    let target_key = make_target_conflict_key(&service_target_key("ns", "my-svc"), None);
    assert!(
        runtime.backend_tls_policy.is_winner("ns/winner", &target_key),
        "older winner should be the precedence winner before the recreate"
    );
    assert!(
        !runtime.backend_tls_policy.is_winner("ns/sibling", &target_key),
        "younger sibling should be conflicted before the recreate"
    );

    // 2. Sanity: a no-op reparse of the winner does NOT change precedence
    //    state and should be detected as not-requeue-worthy by the helper.
    //    (Verified by re-checking is_winner — same result.)
    let winner_noop = make_btp("ns", "winner", "my-svc", "2024-01-01T00:00:00+00:00");
    let _ = handler.parse_policy(winner_noop, &ctx).await;
    assert!(
        runtime.backend_tls_policy.is_winner("ns/winner", &target_key),
        "noop reparse must not flip precedence"
    );

    // 3. Bug scenario: winner is deleted and recreated within one tick
    //    with the SAME name and SAME targets but a NEWER timestamp than
    //    `sibling`. After parse, the timestamp store reflects the new
    //    timestamp, and `sibling` should now win on creation_timestamp
    //    ordering.
    let winner_recreated = make_btp("ns", "winner", "my-svc", "2024-12-01T00:00:00+00:00");
    let old_ts_before_recreate = runtime.backend_tls_policy.timestamp_of("ns/winner");
    let _ = handler.parse_policy(winner_recreated, &ctx).await;
    let new_ts_after_recreate = runtime.backend_tls_policy.timestamp_of("ns/winner");

    assert_ne!(
        old_ts_before_recreate, new_ts_after_recreate,
        "timestamp store must reflect the recreated BTP's new creation_timestamp"
    );

    // The recreated winner is now YOUNGER than sibling, so sibling must
    // now win the target on precedence — confirming the precedence flip
    // that should_requeue_siblings detects via the timestamp delta.
    assert!(
        runtime.backend_tls_policy.is_winner("ns/sibling", &target_key),
        "sibling should now win after the winner was recreated with a newer timestamp"
    );
    assert!(
        !runtime.backend_tls_policy.is_winner("ns/winner", &target_key),
        "recreated winner is now the younger policy and should be conflicted"
    );

    // 4. Direct check on the decision helper: with same target set but a
    //    different timestamp, siblings MUST be requeued. This is the
    //    specific code path that was missing before the fix.
    let targets = vec![target_key.clone()];
    assert!(should_requeue_siblings(
        &targets,
        &targets,
        old_ts_before_recreate,
        new_ts_after_recreate,
    ));
}

#[test]
fn get_siblings_returns_other_policies_targeting_same_service() {
    let runtime = ControllerRuntime::default();
    let target_key = make_target_conflict_key(&service_target_key("ns", "my-svc"), None);

    let winner = ResourceRef::new(
        ResourceKind::BackendTLSPolicy,
        Some("ns".to_string()),
        "winner".to_string(),
    );
    let sibling = ResourceRef::new(
        ResourceKind::BackendTLSPolicy,
        Some("ns".to_string()),
        "sibling".to_string(),
    );

    runtime
        .backend_tls_policy
        .target_mgr()
        .add_ref(target_key.clone(), winner.clone());
    runtime
        .backend_tls_policy
        .target_mgr()
        .add_ref(target_key, sibling.clone());

    let siblings_of_winner = runtime.backend_tls_policy.get_siblings(&winner);
    assert_eq!(siblings_of_winner, vec![sibling]);
}

mod traffic_policy_recovery {
    use super::*;
    use crate::conf_mgr::sync_runtime::resource_processor::{
        handlers::EdgionBackendTrafficPolicyHandler, LocalRawStore, RawStore, ResourceProcessor,
    };
    use edgion_resources::{EdgionBackendTrafficPolicy, ResourceMeta};
    use serde_json::json;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    struct Worker<
        K: crate::conf_mgr::sync_runtime::resource_processor::ResourceStatus
            + kube::Resource
            + Clone
            + std::fmt::Debug
            + serde::Serialize,
    > {
        processor: Arc<ResourceProcessor<K>>,
        source: Arc<LocalRawStore<K>>,
    }

    impl<
            K: crate::conf_mgr::sync_runtime::resource_processor::ResourceStatus
                + kube::Resource
                + Clone
                + std::fmt::Debug
                + serde::Serialize,
        > Worker<K>
    {
        fn new(runtime: &Arc<ControllerRuntime>, handler: impl ProcessorHandler<K> + 'static) -> Self {
            let processor = Arc::new(ResourceProcessor::new(
                K::kind_name(),
                32,
                Arc::new(handler),
                runtime.clone(),
            ));
            let source = Arc::new(LocalRawStore::new());
            processor.set_raw_store(source.clone());
            runtime.processor_registry.register(processor.clone());
            Self { processor, source }
        }

        async fn apply(&self, resource: K) {
            let key = resource.key_name();
            self.source.upsert(key.clone(), Arc::new(resource));
            self.processor.on_event_key(key).await;
        }

        async fn delete(&self, key: &str) {
            self.source.remove(key);
            self.processor.on_event_key(key.to_string()).await;
        }

        async fn step(&self) -> String {
            let queue = self.processor.workqueue();
            let item = tokio::time::timeout(Duration::from_secs(3), queue.dequeue())
                .await
                .expect("expected policy work item")
                .unwrap();
            let source = self.source.get(&item.key).map(|resource| (*resource).clone());
            self.processor
                .process_work_item(&item.key, source, None, item.trigger_chain)
                .await;
            queue.done(&item.key);
            item.key
        }

        fn scheduled(&self) -> u64 {
            self.processor
                .workqueue()
                .metrics()
                .delayed_total
                .load(Ordering::Relaxed)
        }
    }

    fn workers() -> (Worker<BackendTLSPolicy>, Worker<EdgionBackendTrafficPolicy>) {
        let runtime = Arc::new(ControllerRuntime::default());
        // A stable forwarding Route reaches both Services through the same Gateway.
        let route = ResourceRef::new(ResourceKind::HTTPRoute, Some("ns".into()), "route".into());
        for service in ["ns/a", "ns/b", "ns/other"] {
            runtime.service_ref_mgr.seed_forwarding(service.into(), route.clone());
        }
        runtime.gateway_route_index.update_route(
            ResourceKind::HTTPRoute,
            "ns/route",
            &[serde_json::from_value(json!({"name": "gateway"})).unwrap()],
            "ns",
        );
        (
            Worker::new(&runtime, BackendTlsPolicyHandler::default()),
            Worker::new(
                &runtime,
                EdgionBackendTrafficPolicyHandler::new("edgion.io/gateway-controller".into()),
            ),
        )
    }

    fn traffic_policy(name: &str, services: &[&str], authority: bool) -> EdgionBackendTrafficPolicy {
        let targets: Vec<_> = services
            .iter()
            .map(|service| json!({"kind": "Service", "name": service}))
            .collect();
        serde_json::from_value(json!({
            "metadata": {"namespace": "ns", "name": name, "generation": 1},
            "spec": {
                "targetRefs": targets,
                "upstreamAuthority": authority.then(|| json!({"pattern": "*.sandbox.internal", "template": "${ctx:tenant}.sandbox.internal"})),
            }
        })).unwrap()
    }

    fn assert_accepted(worker: &Worker<EdgionBackendTrafficPolicy>, key: &str, expected: bool) {
        let policy = worker.processor.get(key).expect("published traffic policy");
        assert_eq!(
            policy.spec.resolved_target_class,
            expected.then_some(ResolvedPolicyTargetClass::Service)
        );
        let status = policy.spec.current_status.expect("published ancestor status");
        let ancestor = status
            .ancestors
            .iter()
            .find(|entry| entry.ancestor_ref.name == "gateway" && entry.ancestor_ref.namespace.as_deref() == Some("ns"))
            .expect("Gateway ancestor");
        let condition = ancestor
            .conditions
            .iter()
            .find(|cond| cond.type_ == "Accepted")
            .unwrap();
        let (state, reason) = if expected {
            ("True", "Accepted")
        } else {
            ("False", "Invalid")
        };
        assert_eq!(
            (condition.status.as_str(), condition.reason.as_str()),
            (state, reason),
            "{}",
            condition.message
        );
    }

    #[tokio::test]
    async fn rejected_policy_recovers_only_after_the_last_tls_conflict_is_removed() {
        let (tls, traffic) = workers();
        traffic.apply(traffic_policy("traffic", &["a"], true)).await;
        assert_eq!(traffic.step().await, "ns/traffic");
        assert_accepted(&traffic, "ns/traffic", true);

        let mut first = make_btp("ns", "first", "a", "2026-01-01T00:00:00Z");
        let mut second = make_btp("ns", "second", "a", "2026-01-02T00:00:00Z");
        second.spec.target_refs[0].section_name = Some("https".into());
        for source in [first.clone(), second] {
            let key = source.key_name();
            tls.apply(source).await;
            assert_eq!(tls.step().await, key);
            assert_eq!(traffic.step().await, "ns/traffic");
            assert_accepted(&traffic, "ns/traffic", false);
        }

        tls.delete("ns/second").await;
        assert_eq!(tls.step().await, "ns/second");
        assert_eq!(traffic.step().await, "ns/traffic");
        assert_accepted(&traffic, "ns/traffic", false);

        first.spec.validation.hostname = "valid.sandbox.internal".into();
        tls.apply(first.clone()).await;
        assert_eq!(tls.step().await, "ns/first");
        assert_eq!(traffic.step().await, "ns/traffic");
        assert_accepted(&traffic, "ns/traffic", true);

        // This TLS source update is still waiting for its own worker. A concurrent
        // traffic reconcile can only observe the previously published hostname.
        let mut transient = first.clone();
        transient.spec.validation.hostname = "unpublished.other.com".into();
        tls.apply(transient).await;
        traffic.processor.on_event_key("ns/traffic".into()).await;
        assert_eq!(traffic.step().await, "ns/traffic");
        assert_accepted(&traffic, "ns/traffic", true);

        // Replace the queued TLS update. Both published hostnames match the pattern.
        let scheduled = traffic.scheduled();
        first.spec.validation.hostname = "replacement.sandbox.internal".into();
        tls.apply(first.clone()).await;
        assert_eq!(tls.step().await, "ns/first");
        assert_eq!(traffic.scheduled(), scheduled);

        first.spec.validation.hostname = "stale.other.com".into();
        tls.apply(first).await;
        assert_eq!(tls.step().await, "ns/first");
        assert_eq!(traffic.step().await, "ns/traffic");
        assert_accepted(&traffic, "ns/traffic", false);

        tls.delete("ns/first").await;
        assert_eq!(tls.step().await, "ns/first");
        assert_eq!(traffic.step().await, "ns/traffic");
        assert_accepted(&traffic, "ns/traffic", true);
    }

    #[tokio::test]
    async fn coalesced_tls_retarget_revalidates_policies_on_old_and_new_services() {
        let (tls, traffic) = workers();
        for name in ["a", "b", "other"] {
            traffic.apply(traffic_policy(name, &[name], true)).await;
            assert_eq!(traffic.step().await, format!("ns/{name}"));
        }
        let mut source = make_btp("ns", "tls", "a", "2026-01-01T00:00:00Z");
        tls.apply(source.clone()).await;
        assert_eq!(tls.step().await, "ns/tls");
        assert_eq!(traffic.step().await, "ns/a");
        assert_accepted(&traffic, "ns/a", false);
        assert_accepted(&traffic, "ns/b", true);

        let scheduled = traffic.scheduled();
        tls.delete("ns/tls").await;
        source.metadata.uid = Some("recreated".into());
        source.spec.target_refs[0].name = "b".into();
        tls.apply(source).await;
        assert_eq!(tls.processor.workqueue().len(), 1);
        assert_eq!(tls.step().await, "ns/tls");
        assert_eq!(traffic.scheduled() - scheduled, 2);
        let mut seen = [traffic.step().await, traffic.step().await];
        seen.sort();
        assert_eq!(seen, ["ns/a", "ns/b"]);
        assert_accepted(&traffic, "ns/a", true);
        assert_accepted(&traffic, "ns/b", false);
        assert_accepted(&traffic, "ns/other", true);
    }

    #[tokio::test]
    async fn tls_notifications_skip_unaffected_subscribers_and_metadata_only_changes() {
        let (tls, traffic) = workers();
        let mut source = make_btp("ns", "tls", "a", "2026-01-01T00:00:00Z");
        tls.apply(source.clone()).await;
        assert_eq!(tls.step().await, "ns/tls");
        // The multi-target policy starts invalid and is subscribed to both sides of the retarget.
        // The plain policy on the same Service does not consume TLS hostnames.
        for policy in [
            traffic_policy("both", &["a", "b"], true),
            traffic_policy("plain", &["a"], false),
        ] {
            let key = policy.key_name();
            traffic.apply(policy).await;
            assert_eq!(traffic.step().await, key);
        }
        assert_accepted(&traffic, "ns/both", false);
        assert_accepted(&traffic, "ns/plain", true);
        let scheduled = traffic.scheduled();
        source.metadata.resource_version = Some("2".into());
        tls.apply(source.clone()).await;
        assert_eq!(tls.step().await, "ns/tls");
        assert_eq!(traffic.scheduled(), scheduled);

        source.spec.target_refs[0].name = "b".into();
        tls.apply(source).await;
        assert_eq!(tls.step().await, "ns/tls");
        assert_eq!(traffic.scheduled() - scheduled, 1);
        assert_eq!(traffic.step().await, "ns/both");
        assert_accepted(&traffic, "ns/both", false);
    }
}

#[tokio::test]
async fn bare_policy_keeps_raw_winner_identity_and_semantic_target_dependencies() {
    let (ctx, runtime) = make_ctx();
    let handler = BackendTlsPolicyHandler::default();
    runtime.service_ref_mgr.seed_forwarding(
        "default/svc".into(),
        ResourceRef::new(ResourceKind::HTTPRoute, Some("default".into()), "route".into()),
    );
    runtime.gateway_route_index.update_route(
        ResourceKind::HTTPRoute,
        "default/route",
        &[ParentReference {
            group: None,
            kind: None,
            namespace: None,
            name: "gateway".into(),
            section_name: None,
            port: None,
        }],
        "default",
    );
    let mut source = make_btp("default", "bare", "svc", "2026-01-01T00:00:00Z");
    source.metadata.namespace = None;
    let owner = ResourceRef::new(ResourceKind::BackendTLSPolicy, None, "bare".into());
    let ProcessResult::Continue(mut parsed) = handler.parse(source, &ctx).await else {
        panic!()
    };
    assert_eq!(
        parsed.spec.resolved_target_class,
        Some(ResolvedPolicyTargetClass::Service)
    );
    handler.update_status(&mut parsed, &ctx, &[]);
    assert!(parsed
        .status
        .as_ref()
        .unwrap()
        .ancestors
        .iter()
        .any(|a| a.conditions.iter().any(|c| c.type_ == "Accepted" && c.status == "True")));
    assert_eq!(runtime.service_ref_mgr.owner_targets(&owner.key()), ["default/svc"]);
    parsed.spec.target_refs[0].name = "next".into();
    let ProcessResult::Continue(mut replaced) = handler.parse(parsed, &ctx).await else {
        panic!()
    };
    assert_eq!(runtime.service_ref_mgr.owner_targets(&owner.key()), ["default/next"]);
    replaced.metadata.namespace = Some("".into());
    assert!(handler.evaluate_target(&replaced, &ctx).target.is_none());
    replaced.metadata.namespace = None;
    handler.on_delete(&replaced, &ctx).await;
    assert!(runtime.service_ref_mgr.owner_targets(&owner.key()).is_empty());
    assert!(runtime
        .backend_tls_policy
        .target_mgr()
        .get_dependencies(&owner.key())
        .is_empty());
}

fn material_policy(kind: &str, count: usize) -> BackendTLSPolicy {
    let mut policy = make_btp("apps", "material-policy", "backend", "2024-01-01T00:00:00Z");
    policy.spec.validation.well_known_ca_certificates = None;
    policy.spec.validation.ca_certificate_refs = Some(
        (0..count)
            .map(|i| BackendTLSPolicyCACertificateRef {
                group: String::new(),
                kind: kind.into(),
                name: format!("ca-{i}"),
            })
            .collect(),
    );
    policy
}

fn material_parse_observed(policy: BackendTLSPolicy, ctx: &HandlerContext) -> (BackendTLSPolicy, Vec<&'static str>) {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    super::super::super::credential::pipeline::observe_bound_reads(|| {
        let handler = BackendTlsPolicyHandler::default();
        let mut future = std::pin::pin!(handler.parse_policy(policy, ctx));
        let Poll::Ready(ProcessResult::Continue(parsed)) =
            future.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("BTP parse must not suspend");
        };
        parsed
    })
}

#[test]
fn backend_tls_actual_ca_kind_pairing_status_and_repair_are_readonly() {
    use k8s_openapi::api::core::v1::{ConfigMap, Secret};
    use k8s_openapi::ByteString;
    use std::collections::{BTreeMap, HashMap, HashSet};
    let (ctx, runtime) = make_ctx();
    runtime.service_ref_mgr.seed_forwarding(
        "apps/backend".into(),
        ResourceRef::new(ResourceKind::HTTPRoute, Some("apps".into()), "route".into()),
    );
    runtime.gateway_route_index.update_route(
        ResourceKind::HTTPRoute,
        "apps/route",
        &[ParentReference {
            group: Some("gateway.networking.k8s.io".into()),
            kind: Some("Gateway".into()),
            namespace: Some("apps".into()),
            name: "gateway".into(),
            section_name: None,
            port: None,
        }],
        "apps",
    );
    let mut policy = material_policy("Secret", 1);
    policy
        .spec
        .validation
        .ca_certificate_refs
        .as_mut()
        .unwrap()
        .push(BackendTLSPolicyCACertificateRef {
            group: String::new(),
            kind: "ConfigMap".into(),
            name: "ca-0".into(),
        });
    let secret = Secret {
        metadata: ObjectMeta {
            name: Some("ca-0".into()),
            namespace: Some("apps".into()),
            ..Default::default()
        },
        data: Some(BTreeMap::from([("ca.crt".into(), ByteString(b"ca".to_vec()))])),
        ..Default::default()
    };
    runtime
        .secret_store
        .update(HashMap::from([("apps/ca-0".into(), secret)]), &HashSet::new());
    let (first, reads) = material_parse_observed(policy.clone(), &ctx);
    assert!(!reads.is_empty());
    assert!(!BackendTlsPolicyHandler::all_runtime_refs_resolved(&first));
    assert!(first.spec.resolved_target_class.is_none());
    let fields = BackendTlsRefs::from_policy(&first);
    assert!(fields.ca(0).unwrap().resolved());
    assert!(!fields.ca(1).unwrap().resolved());
    let owner = ResourceRef::new(
        ResourceKind::BackendTLSPolicy,
        Some("apps".into()),
        "material-policy".into(),
    );
    let dependencies: BTreeSet<_> = runtime
        .secret_ref_manager
        .get_dependencies(&owner.key())
        .into_iter()
        .collect();
    assert_eq!(dependencies.len(), 2);
    let mut status = None;
    let (_, status_reads) = super::super::super::credential::pipeline::observe_bound_reads(|| {
        BackendTlsPolicyHandler::default().update_policy_status(&first, &mut status, &ctx, &[]);
    });
    assert!(status_reads.is_empty());
    let ancestors = &status.as_ref().unwrap().ancestors;
    assert_eq!(ancestors.len(), 1);
    assert_eq!(ancestors[0].ancestor_ref.name, "gateway");
    for (kind, value, reason) in [
        ("ResolvedRefs", "False", "InvalidCACertificateRef"),
        ("Accepted", "True", "Accepted"),
    ] {
        let condition = ancestors[0].conditions.iter().find(|c| c.type_ == kind).unwrap();
        assert_eq!(condition.status, value);
        assert_eq!(condition.reason, reason);
    }
    assert_eq!(
        runtime
            .secret_ref_manager
            .get_dependencies(&owner.key())
            .into_iter()
            .collect::<BTreeSet<_>>(),
        dependencies
    );
    runtime.configmap_store.update(
        HashMap::from([(
            "apps/ca-0".into(),
            ConfigMap {
                metadata: ObjectMeta {
                    name: Some("ca-0".into()),
                    namespace: Some("apps".into()),
                    ..Default::default()
                },
                data: Some(BTreeMap::from([("ca.crt".into(), "configmap-ca".into())])),
                ..Default::default()
            },
        )]),
        &HashSet::new(),
    );
    let (repaired, _) = material_parse_observed(policy, &ctx);
    assert!(BackendTlsPolicyHandler::all_runtime_refs_resolved(&repaired));
    assert!(repaired.spec.resolved_target_class.is_some());
    assert_eq!(repaired.spec.resolved_ca_certificates.as_ref().unwrap().len(), 2);
    let (_, status_reads) = super::super::super::credential::pipeline::observe_bound_reads(|| {
        BackendTlsPolicyHandler::default().update_policy_status(&repaired, &mut status, &ctx, &[]);
    });
    assert!(status_reads.is_empty());
    assert_eq!(
        runtime
            .secret_ref_manager
            .get_dependencies(&owner.key())
            .into_iter()
            .collect::<BTreeSet<_>>(),
        dependencies
    );
    let ancestors = &status.as_ref().unwrap().ancestors;
    assert_eq!(ancestors.len(), 1);
    for kind in ["ResolvedRefs", "Accepted"] {
        let condition = ancestors[0].conditions.iter().find(|c| c.type_ == kind).unwrap();
        assert_eq!(condition.status, "True");
        assert_eq!(
            condition.reason,
            if kind == "ResolvedRefs" {
                "ResolvedRefs"
            } else {
                "Accepted"
            }
        );
    }
}

#[test]
fn backend_tls_bounds_and_invalid_fields_clear_forged_material_before_effects() {
    use k8s_openapi::api::core::v1::Secret;
    for case in ["eight", "nine", "core", "name", "owner-name", "owner-ns"] {
        let (ctx, runtime) = make_ctx();
        let mut policy = material_policy(
            "Secret",
            if case == "nine" {
                9
            } else if case == "eight" {
                8
            } else {
                1
            },
        );
        match case {
            "core" => policy.spec.validation.ca_certificate_refs.as_mut().unwrap()[0].group = "core".into(),
            "name" => policy.spec.validation.ca_certificate_refs.as_mut().unwrap()[0]
                .name
                .clear(),
            "owner-name" => policy.metadata.name = Some("bad/name".into()),
            "owner-ns" => policy.metadata.namespace = Some(String::new()),
            _ => {}
        }
        if case == "nine" {
            policy.spec.options = Some([("edgion.io/client-certificate-ref".into(), "ca-0".into())].into());
        }
        let owner = ResourceRef::new(
            ResourceKind::BackendTLSPolicy,
            policy.metadata.namespace.clone(),
            policy.metadata.name.clone().unwrap(),
        );
        policy.spec.resolved_ca_certificates = Some(vec![Secret::default(); 4096]);
        policy.spec.resolved_client_certificate = Some(Secret::default());
        let handler = BackendTlsPolicyHandler::default();
        let errors = handler.validate(&policy, &ctx);
        if case == "nine" {
            assert!(errors.iter().any(|e| e.contains("at most 8")));
            assert!(errors.len() < 5);
        }
        let (parsed, reads) = material_parse_observed(policy, &ctx);
        assert!(parsed.spec.resolved_ca_certificates.is_none());
        assert!(parsed.spec.resolved_client_certificate.is_none());
        if case == "eight" {
            assert_eq!(runtime.secret_ref_manager.get_dependencies(&owner.key()).len(), 8);
            assert!(!reads.is_empty());
        } else {
            assert!(reads.is_empty(), "{case}: {reads:?}");
            assert!(runtime.secret_ref_manager.get_dependencies(&owner.key()).is_empty());
        }
        let mut forged = parsed;
        forged.spec.resolved_ca_certificates = Some(vec![Secret::default(); 4096]);
        let (_, reads) = super::super::super::credential::pipeline::observe_bound_reads(|| {
            handler.update_policy_status(&forged, &mut None, &ctx, &[])
        });
        assert!(reads.is_empty());
        assert!(!BackendTlsRefs::from_policy(&forged).all_materials_resolved());
    }
}

#[test]
fn backend_tls_eight_actual_materials_and_system_client_option_publish_correctly() {
    use k8s_openapi::api::core::v1::Secret;
    use k8s_openapi::ByteString;
    use std::collections::{HashMap, HashSet};
    let (ctx, runtime) = make_ctx();
    runtime.secret_store.update(
        (0..8)
            .map(|i| {
                (
                    format!("apps/ca-{i}"),
                    Secret {
                        metadata: ObjectMeta {
                            name: Some(format!("ca-{i}")),
                            namespace: Some("apps".into()),
                            ..Default::default()
                        },
                        data: Some(
                            [
                                ("ca.crt".into(), ByteString(b"ca".to_vec())),
                                ("tls.crt".into(), ByteString(b"crt".to_vec())),
                                ("tls.key".into(), ByteString(b"key".to_vec())),
                            ]
                            .into(),
                        ),
                        ..Default::default()
                    },
                )
            })
            .collect::<HashMap<_, _>>(),
        &HashSet::new(),
    );
    let (parsed, reads) = material_parse_observed(material_policy("Secret", 8), &ctx);
    assert!(!reads.is_empty());
    assert_eq!(parsed.spec.resolved_ca_certificates.as_ref().unwrap().len(), 8);
    assert!(BackendTlsPolicyHandler::all_runtime_refs_resolved(&parsed));
    assert!(parsed.spec.resolved_target_class.is_some());
    let mut system = make_btp("apps", "material-policy", "backend", "2024-01-01T00:00:00Z");
    system.spec.options = Some([("edgion.io/client-certificate-ref".into(), "  ca-0  ".into())].into());
    let (parsed, _) = material_parse_observed(system.clone(), &ctx);
    assert!(parsed.spec.resolved_ca_certificates.is_none());
    assert_eq!(
        parsed
            .spec
            .resolved_client_certificate
            .as_ref()
            .unwrap()
            .metadata
            .name
            .as_deref(),
        Some("ca-0")
    );
    assert!(BackendTlsPolicyHandler::all_runtime_refs_resolved(&parsed));
    system.spec.options = None;
    let (parsed, _) = material_parse_observed(system, &ctx);
    assert!(parsed.spec.resolved_client_certificate.is_none());
    let owner = ResourceRef::new(
        ResourceKind::BackendTLSPolicy,
        Some("apps".into()),
        "material-policy".into(),
    );
    assert!(runtime.secret_ref_manager.get_dependencies(&owner.key()).is_empty());
}
