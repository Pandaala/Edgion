use super::*;
use crate::conf_mgr::sync_runtime::resource_processor::status_utils::{
    condition_false, condition_reasons, condition_true, condition_types,
};
use crate::conf_mgr::sync_runtime::resource_processor::{ProcessorHandler, ResourceProcessor};
use edgion_resources::prelude_resources::Gateway;
use edgion_resources::resources::common::SecretObjectReference;
use edgion_resources::resources::edgion_acme::AcmeExternalAccountBinding;
use edgion_resources::resources::gateway::{GatewaySpec, Listener};
use http::{Response, StatusCode};
use kube::client::Body;
use serde_json::json;
use std::convert::Infallible;
use tower::service_fn;

struct NoopGatewayHandler;

#[async_trait::async_trait]
impl ProcessorHandler<Gateway> for NoopGatewayHandler {}

struct NoopAcmeHandler;

#[async_trait::async_trait]
impl ProcessorHandler<EdgionAcme> for NoopAcmeHandler {}

fn test_gateway() -> Gateway {
    Gateway {
        metadata: kube::api::ObjectMeta {
            namespace: Some("default".to_string()),
            name: Some("gw".to_string()),
            generation: Some(1),
            ..Default::default()
        },
        spec: GatewaySpec {
            shared_listener_admission_pending: false,
            current_status: Some(
                serde_json::from_value(serde_json::json!({
                    "listeners": [{"name":"http", "supportedKinds":[], "attachedRoutes":0, "conditions":[]}]
                }))
                .unwrap(),
            ),
            gateway_class_name: "edgion".to_string(),
            listeners: Some(vec![Listener {
                name: "http".to_string(),
                hostname: None,
                port: 80,
                protocol: "HTTP".to_string(),
                tls: None,
                allowed_routes: None,
            }]),
            addresses: None,
            tls: None,
            allowed_listeners: None,
            infrastructure: None,
            default_scope: None,
            resolved_inbound_proxy_protocol: Default::default(),
        },
        status: None,
    }
}

fn test_leaf_pem(hours_until_expiry: i64) -> String {
    let now = ::time::OffsetDateTime::now_utc();
    let mut params = rcgen::CertificateParams::new(vec!["example.com".to_string()]).unwrap();
    params.not_before = now - ::time::Duration::hours(2);
    params.not_after = now + ::time::Duration::hours(hours_until_expiry);
    params.self_signed(&rcgen::KeyPair::generate().unwrap()).unwrap().pem()
}

fn test_acme() -> EdgionAcme {
    edgion_resources::yaml::from_str(
        r#"
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  namespace: default
  name: test
  uid: uid-1
  generation: 1
spec:
  email: admin@example.com
  privateKeySecretRef:
    name: account
  domains:
    - example.com
  challenge:
    type: http-01
    gatewayRef:
      name: gw
  storage:
    secretName: certificate
"#,
    )
    .expect("test EdgionAcme must deserialize")
}

fn eligibility_runtime(processed: &mut EdgionAcme) -> Arc<ControllerRuntime> {
    let runtime = Arc::new(ControllerRuntime::default());
    publish_test_gateway(&runtime, test_gateway());

    processed.spec.resolved_listener_attachments =
        Some(resolve_acme_listener_attachments(processed, &runtime).expect("test Gateway attachment must resolve"));
    let generation = processed.metadata.generation;
    let status = processed.spec.current_status.get_or_insert_with(Default::default);
    status.conditions = vec![
        condition_true(
            condition_types::ACCEPTED,
            condition_reasons::ACCEPTED,
            "Resource accepted",
            generation,
        ),
        condition_true(
            condition_types::RESOLVED_REFS,
            condition_reasons::RESOLVED_REFS,
            "References resolved",
            generation,
        ),
    ];
    let acme_processor = Arc::new(ResourceProcessor::<EdgionAcme>::new(
        "EdgionAcme",
        8,
        Arc::new(NoopAcmeHandler),
        runtime.clone(),
    ));
    acme_processor.save(processed.clone());
    runtime.processor_registry.register(acme_processor);
    runtime
}

fn test_attempt(client: Client, acme: EdgionAcme, runtime: Arc<ControllerRuntime>, generation: u64) -> AcmeAttempt {
    let serving_attachments = resolve_acme_listener_attachments(&acme, &runtime).unwrap_or_default();
    AcmeAttempt {
        attempt_id: "test-attempt".to_string(),
        client,
        acme,
        runtime,
        leader: None,
        leader_fence: None,
        serving_attachments,
        certificate_issued: Arc::new(AtomicBool::new(false)),
        generation,
        cancel: CancellationToken::new(),
    }
}

fn empty_acme_list() -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "apiVersion": "edgion.io/v1",
                "kind": "EdgionAcmeList",
                "metadata": {"resourceVersion": "1"},
                "items": []
            }))
            .expect("response JSON must serialize"),
        ))
        .expect("response must build")
}

#[tokio::test]
async fn certificate_publication_rechecks_authority_between_writes() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    // Simulate a completed CA request, then change the resource before
    // publication or between its writes. No live CA or sleeps are needed.
    for (scenario, expected_paths) in [
        (
            "gateway-republish",
            vec![
                "/api/v1/namespaces/default/secrets",
                "/apis/edgion.io/v1/namespaces/default/edgiontls/acme-test",
                "/apis/edgion.io/v1/namespaces/default/edgionacmes/test/status",
            ],
        ),
        (
            "current",
            vec![
                "/api/v1/namespaces/default/secrets",
                "/apis/edgion.io/v1/namespaces/default/edgiontls/acme-test",
                "/apis/edgion.io/v1/namespaces/default/edgionacmes/test/status",
            ],
        ),
        ("uid", vec![]),
        ("generation", vec![]),
        ("deleted", vec![]),
        ("get-error", vec![]),
        ("stopped", vec![]),
        ("stop-during-get", vec![]),
        ("ownership", vec![]),
        ("after-secret", vec!["/api/v1/namespaces/default/secrets"]),
        (
            "after-tls",
            vec![
                "/api/v1/namespaces/default/secrets",
                "/apis/edgion.io/v1/namespaces/default/edgiontls/acme-test",
            ],
        ),
    ] {
        let capture = NotificationCapture::install();
        let mut acme = test_acme();
        acme.metadata.resource_version = Some("10".into());
        acme.spec.auto_edgion_tls.enabled = true;
        let runtime = eligibility_runtime(&mut acme.clone());
        if scenario == "ownership" {
            runtime
                .processor_registry
                .register(Arc::new(ResourceProcessor::<Gateway>::new(
                    "Gateway",
                    8,
                    Arc::new(NoopGatewayHandler),
                    runtime.clone(),
                )));
        }
        if scenario == "stopped" {
            ACME_SERVICE.lock().take();
        }
        let writes = Arc::new(Mutex::new(Vec::new()));
        let recorded = writes.clone();
        let mut current = acme.clone();
        // A status-only resourceVersion change does not retire an attempt.
        current.metadata.resource_version = Some("11".into());
        if scenario == "uid" {
            current.metadata.uid = Some("replacement".into());
        }
        if scenario == "generation" {
            current.metadata.generation = Some(2);
        }
        let feedback_runtime = runtime.clone();
        let client = Client::new(
            service_fn(move |request: http::Request<Body>| {
                let recorded = recorded.clone();
                let mut current = current.clone();
                let feedback_runtime = feedback_runtime.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    let value = if parts.method == http::Method::GET && parts.uri.path().contains("/edgionacmes/") {
                        if scenario == "stop-during-get" {
                            ACME_SERVICE.lock().take();
                        }
                        if scenario == "deleted" || scenario == "get-error" {
                            let code = if scenario == "deleted" { 404 } else { 503 };
                            return Ok::<_, Infallible>(
                                Response::builder()
                                    .status(code)
                                    .header(http::header::CONTENT_TYPE, "application/json")
                                    .body(Body::from(
                                        json!({"apiVersion":"v1", "kind":"Status", "status":"Failure",
                                    "message":"test read failure", "reason":"Unavailable", "code":code})
                                        .to_string()
                                        .into_bytes(),
                                    ))
                                    .unwrap(),
                            );
                        }
                        let count = recorded.lock().len();
                        if (scenario == "after-secret" && count >= 1) || (scenario == "after-tls" && count >= 2) {
                            current.metadata.generation = Some(2);
                        }
                        serde_json::to_value(current).unwrap()
                    } else if parts.method == http::Method::GET {
                        return Ok::<_, Infallible>(
                            Response::builder()
                                .status(404)
                                .header(http::header::CONTENT_TYPE, "application/json")
                                .body(Body::from(
                                    json!({"apiVersion":"v1", "kind":"Status", "status":"Failure",
                                            "message":"not found", "reason":"NotFound", "code":404})
                                    .to_string()
                                    .into_bytes(),
                                ))
                                .unwrap(),
                        );
                    } else {
                        assert_eq!(
                            parts.method,
                            if parts.uri.path().ends_with("/secrets") {
                                http::Method::POST
                            } else {
                                http::Method::PATCH
                            }
                        );
                        let value: serde_json::Value =
                            serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap();
                        recorded.lock().push((parts.uri.path().to_string(), value.clone()));
                        if scenario == "gateway-republish" && parts.uri.path().ends_with("/secrets") {
                            let mut gateway = test_gateway();
                            gateway.metadata.resource_version = Some("22".into());
                            publish_test_gateway(&feedback_runtime, gateway);
                        }
                        if parts.uri.path().ends_with("/status") {
                            let mut response = serde_json::to_value(current).unwrap();
                            response["status"] = value["status"].clone();
                            response
                        } else {
                            value
                        }
                    };
                    Ok::<_, Infallible>(
                        Response::builder()
                            .header(http::header::CONTENT_TYPE, "application/json")
                            .body(Body::from(value.to_string().into_bytes()))
                            .unwrap(),
                    )
                }
            }),
            "default",
        );
        let api = Api::namespaced(client.clone(), "default");
        let attempt = test_attempt(client.clone(), acme, runtime, capture.generation);
        let result = publish_certificate(
            &client,
            &api,
            &attempt,
            &AcmeCertificateResult {
                certificate_pem: test_leaf_pem(4),
                private_key_pem: Zeroizing::new("test key".into()),
            },
            "test-account",
        )
        .await;
        assert_eq!(
            result.is_ok(),
            matches!(scenario, "current" | "gateway-republish"),
            "{scenario}: {result:?}"
        );
        let writes = writes.lock();
        let paths: Vec<_> = writes.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, expected_paths, "{scenario}");
        if scenario == "current" {
            assert_eq!(writes[2].1["metadata"]["uid"], "uid-1");
            assert_eq!(writes[2].1["metadata"]["resourceVersion"], "11");
            assert_eq!(writes[2].1["status"]["phase"], "Ready");
        }
    }
}

fn publish_test_gateway(runtime: &Arc<ControllerRuntime>, gateway: Gateway) {
    let processor = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        8,
        Arc::new(NoopGatewayHandler),
        runtime.clone(),
    ));
    processor.save(gateway);
    runtime.processor_registry.register(processor);
}

#[tokio::test(start_paused = true)]
async fn operation_guards_retain_local_state_through_transient_reads() {
    let _lock = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let acme = test_acme();
    let runtime = eligibility_runtime(&mut acme.clone());
    let fail_next = Arc::new(AtomicBool::new(false));
    let response_fail = fail_next.clone();
    let response_acme = acme.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            assert_eq!(request.method(), http::Method::GET);
            let fail = response_fail.swap(false, Ordering::SeqCst);
            let body = serde_json::to_value(&response_acme).unwrap();
            async move {
                Ok::<_, Infallible>(test_api_response(
                    if fail { 503 } else { 200 },
                    if fail {
                        json!({"apiVersion":"v1", "kind":"Status", "status":"Failure", "reason":"Unavailable", "code":503})
                    } else {
                        body
                    },
                ))
            }
        }),
        "default",
    );
    let attempt = test_attempt(client, acme, runtime, capture.generation);
    let mut completed_operations = Vec::new();
    for operation in [
        "activate HTTP-01 challenge",
        "finalize ACME order",
        "persist ACME account credentials",
    ] {
        fail_next.store(true, Ordering::SeqCst);
        let before = Instant::now();
        attempt.check(operation).await.unwrap();
        assert!(Instant::now().duration_since(before) >= CONTROL_PLANE_RECHECK_DELAY);
        completed_operations.push(operation);
    }
    assert_eq!(completed_operations.len(), 3);
    fail_next.store(true, Ordering::SeqCst);
    let check = attempt.check("finalize ACME order");
    tokio::pin!(check);
    tokio::select! { result = &mut check => panic!("guard must await uncertainty: {result:?}"), _ = tokio::task::yield_now() => {} }
    attempt.cancel.cancel();
    assert!(check.await.is_err());
}

fn test_api_response(code: u16, value: serde_json::Value) -> Response<Body> {
    Response::builder()
        .status(code)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string().into_bytes()))
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn account_secret_conflict_adopts_concurrent_credentials_or_retries_empty_snapshot() {
    let _lock = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    for scenario in ["credentials", "empty", "replaced", "corrupt"] {
        let acme = test_acme();
        let runtime = eligibility_runtime(&mut acme.clone());
        let snapshot: Secret = serde_json::from_value(json!({"apiVersion":"v1", "kind":"Secret",
                "metadata":{"name":"account", "namespace":"default", "uid":"account-uid", "resourceVersion":"10"}}))
        .unwrap();
        // Deserialization is the production validation boundary here;
        // account restoration itself remains the ACME client's operation.
        let winner = json!({"id":"https://ca.example/account/winner", "key_pkcs8":"AQID", "directory":"https://ca.example/directory"}).to_string();
        let mut refreshed = snapshot.clone();
        refreshed.metadata.resource_version = Some("11".into());
        if scenario == "replaced" {
            refreshed.metadata.uid = Some("replacement-uid".into());
        }
        if matches!(scenario, "credentials" | "corrupt") {
            refreshed.data = Some(BTreeMap::from([(
                edgion_resources::credentials::ACME_ACCOUNT_KEY.to_string(),
                ByteString(if scenario == "credentials" {
                    winner.as_bytes().to_vec()
                } else {
                    b"invalid".to_vec()
                }),
            )]));
        }
        let patches = Arc::new(Mutex::new(Vec::new()));
        let recorded = patches.clone();
        let response_acme = acme.clone();
        let client = Client::new(
            service_fn(move |request: http::Request<Body>| {
                let recorded = recorded.clone();
                let refreshed = refreshed.clone();
                let response_acme = response_acme.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    if parts.uri.path().contains("/edgionacmes/") {
                        assert_eq!(parts.method, http::Method::GET);
                        return Ok::<_, Infallible>(test_api_response(
                            200,
                            serde_json::to_value(response_acme).unwrap(),
                        ));
                    }
                    if parts.method == http::Method::PATCH {
                        let patch: serde_json::Value =
                            serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap();
                        assert_eq!(patch["metadata"]["uid"], "account-uid");
                        let mut patches = recorded.lock();
                        assert_eq!(
                            patch["metadata"]["resourceVersion"],
                            if patches.is_empty() { "10" } else { "11" }
                        );
                        patches.push(patch);
                        if patches.len() == 1 {
                            return Ok(test_api_response(
                                409,
                                json!({"apiVersion":"v1", "kind":"Status", "status":"Failure", "reason":"Conflict", "code":409}),
                            ));
                        }
                    }
                    Ok(test_api_response(200, serde_json::to_value(refreshed).unwrap()))
                }
            }),
            "default",
        );
        let attempt = test_attempt(client, acme, runtime, capture.generation);
        let result = persist_registered_account(
            &attempt,
            snapshot,
            &Zeroizing::new("newly registered credentials".into()),
        )
        .await;
        match scenario {
            "credentials" => {
                let adopted = result.unwrap().unwrap();
                assert_eq!(
                    serde_json::to_value(adopted).unwrap()["id"],
                    "https://ca.example/account/winner"
                );
                assert_eq!(patches.lock().len(), 1);
            }
            "empty" => {
                assert!(result.unwrap().is_none());
                assert_eq!(patches.lock().len(), 2);
            }
            _ => {
                assert!(result.is_err());
                assert_eq!(patches.lock().len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn resource_notification_preserves_issued_certificate_but_cancels_preissuance() {
    let _lock = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let acme = test_acme();
    let runtime = eligibility_runtime(&mut acme.clone());
    let client = Client::new(
        service_fn(|_: http::Request<Body>| async { Ok::<_, Infallible>(test_api_response(500, json!({}))) }),
        "default",
    );
    let mut worker = AcmeServiceWorker {
        client,
        runtime,
        leader: None,
        generation: capture.generation,
        cancel: CancellationToken::new(),
        schedules: HashMap::new(),
        jobs: FuturesUnordered::new(),
    };
    for issued in [false, true] {
        let cancel = CancellationToken::new();
        worker.schedules.insert(
            "default/test".into(),
            ResourceSchedule {
                busy: true,
                active_cancel: Some(cancel.clone()),
                certificate_issued: Some(Arc::new(AtomicBool::new(issued))),
                ..Default::default()
            },
        );
        worker.enqueue_check("default/test".into(), TriggerKind::Resource);
        assert_eq!(cancel.is_cancelled(), !issued);
        assert_eq!(worker.schedules["default/test"].pending, Some(TriggerKind::Resource));
        assert!(worker.jobs.is_empty());
    }
}

#[tokio::test]
async fn corrected_http01_wait_can_schedule_with_persisted_validation_error() {
    use crate::conf_mgr::sync_runtime::resource_processor::{handlers::EdgionAcmeHandler, WorkItemResult};
    use edgion_resources::resources::edgion_acme::AcmeChallenge;

    let _lock = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let runtime = Arc::new(ControllerRuntime::default());
    publish_test_gateway(&runtime, test_gateway());
    let processor = Arc::new(ResourceProcessor::<EdgionAcme>::new(
        "EdgionAcme",
        8,
        Arc::new(EdgionAcmeHandler::new()),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());

    let mut acme = test_acme();
    let patches = Arc::new(Mutex::new(Vec::new()));
    for (generation, delay, accepted) in [(1, "10m", "False"), (2, "5s", "True")] {
        acme.metadata.generation = Some(generation);
        acme.metadata.resource_version = Some(generation.to_string());
        let AcmeChallenge::Http01 {
            wait_instead_of_self_check,
            ..
        } = &mut acme.spec.challenge;
        *wait_instead_of_self_check = Some(delay.into());
        let WorkItemResult::Processed {
            persisted_status: Some(status),
            ..
        } = processor.on_init_apply(acme.clone(), None).await
        else {
            panic!("processor must produce a Kubernetes status payload");
        };
        acme.status = Some(serde_json::from_value::<EdgionAcmeStatus>(status).unwrap());
        let status = acme.status.as_ref().unwrap();
        let condition = status.conditions.iter().find(|c| c.type_ == "Accepted").unwrap();
        assert_eq!(condition.observed_generation, Some(generation));
        assert_eq!(condition.status, accepted);
        assert!(status
            .last_failure_reason
            .as_deref()
            .unwrap()
            .contains("10m challenge lifetime"));

        let source = json!(acme);
        let recorded = patches.clone();
        let client = Client::new(
            service_fn(move |request: http::Request<Body>| {
                let source = source.clone();
                let recorded = recorded.clone();
                async move {
                    if request.method() == http::Method::PATCH {
                        let patch: serde_json::Value =
                            serde_json::from_slice(&request.into_body().collect_bytes().await.unwrap()).unwrap();
                        recorded.lock().push(patch);
                    }
                    Ok::<_, Infallible>(test_api_response(200, source))
                }
            }),
            "default",
        );
        for trigger in [TriggerKind::Resource, TriggerKind::Admin, TriggerKind::Startup] {
            let outcome = check_resource(
                client.clone(),
                runtime.clone(),
                None,
                capture.generation,
                CancellationToken::new(),
                "default/test",
                trigger,
            )
            .await;
            if generation == 1 {
                assert!(matches!(outcome, CheckOutcome::Idle), "{trigger:?} should be blocked");
            } else {
                assert!(matches!(outcome, CheckOutcome::Start(_)), "{trigger:?} should start");
            }
        }
        let patches = patches.lock();
        assert_eq!(patches.len(), if generation == 1 { 0 } else { 3 });
        for patch in patches.iter() {
            assert_eq!(patch["status"]["scheduler"]["observedGeneration"], generation);
            assert_eq!(patch["status"]["scheduler"]["attemptsUsed"], 1);
        }
    }
}

#[tokio::test]
async fn exhausted_interrupted_attempt_recovers_failed_without_reservation() {
    let _lock = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    for phase in [AcmeCertPhase::Issuing, AcmeCertPhase::Renewing] {
        let mut acme = test_acme();
        acme.metadata.resource_version = Some("10".into());
        acme.status = Some(EdgionAcmeStatus {
            phase,
            scheduler: Some(AcmeSchedulerStatus {
                observed_generation: 1,
                attempts_used: MAX_INITIAL_ATTEMPTS,
                attempt_id: Some("interrupted".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let runtime = eligibility_runtime(&mut acme.clone());
        let patches = Arc::new(Mutex::new(Vec::new()));
        let fail_write = Arc::new(AtomicBool::new(true));
        let recorded = patches.clone();
        let response_fail = fail_write.clone();
        let client = Client::new(
            service_fn(move |request: http::Request<Body>| {
                let acme = acme.clone();
                let recorded = recorded.clone();
                let response_fail = response_fail.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    if parts.method == http::Method::PATCH {
                        let patch: serde_json::Value =
                            serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap();
                        assert_eq!(patch["status"]["phase"], "Failed");
                        assert!(patch["status"].get("scheduler").is_none());
                        assert_eq!(patch["metadata"]["uid"], "uid-1");
                        recorded.lock().push(patch);
                        if response_fail.swap(false, Ordering::SeqCst) {
                            return Ok::<_, Infallible>(test_api_response(
                                503,
                                json!({"kind":"Status", "apiVersion":"v1", "status":"Failure", "reason":"Unavailable", "code":503}),
                            ));
                        }
                    }
                    Ok::<_, Infallible>(test_api_response(200, serde_json::to_value(acme).unwrap()))
                }
            }),
            "default",
        );
        for expected_retry in [true, false] {
            let outcome = check_resource(
                client.clone(),
                runtime.clone(),
                None,
                capture.generation,
                CancellationToken::new(),
                "default/test",
                TriggerKind::Startup,
            )
            .await;
            assert_eq!(matches!(outcome, CheckOutcome::Recheck(_, _)), expected_retry);
            if !expected_retry {
                assert!(matches!(outcome, CheckOutcome::Idle));
            }
        }
        assert_eq!(patches.lock().len(), 2);
    }
}

#[tokio::test]
async fn renewal_survives_fifth_failure_and_respects_checkpoint_on_restart() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let mut acme = test_acme();
    acme.metadata.resource_version = Some("10".into());
    let runtime = eligibility_runtime(&mut acme.clone());
    let expiry = format_rfc3339(SystemTime::now() + Duration::from_secs(7 * 86400));
    let mut raw = json!(acme);
    raw["status"] = json!({
        "phase": "Failed",
        "certificateNotBefore": "2025-01-01T00:00:00Z",
        "certificateNotAfter": expiry,
        "secretName": "certificate",
        "scheduler": {"observedGeneration": 1, "attemptsUsed": 4}
    });

    // Replace each manager's fields on apply. A merge would hide missing expiry in lifecycle patches.
    let source = Arc::new(Mutex::new(raw));
    let server = source.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            let server = server.clone();
            async move {
                let (parts, body) = request.into_parts();
                if parts.uri.path().ends_with("/secrets/account") {
                    assert_eq!(server.lock()["status"]["phase"], "Renewing");
                    return Ok::<_, Infallible>(test_api_response(
                        503,
                        json!({
                            "kind":"Status", "apiVersion":"v1", "status":"Failure", "reason":"Unavailable", "code":503
                        }),
                    ));
                }
                if parts.method == http::Method::PATCH {
                    let patch: serde_json::Value =
                        serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap();
                    let mut resource = server.lock();
                    let status = &mut resource["status"];
                    if let Some(scheduler) = patch["status"].get("scheduler") {
                        status["scheduler"] = scheduler.clone();
                    } else {
                        let scheduler = status["scheduler"].take();
                        *status = patch["status"].clone();
                        status["scheduler"] = scheduler;
                    }
                }
                Ok(test_api_response(200, server.lock().clone()))
            }
        }),
        "default",
    );
    let check = |trigger| {
        check_resource(
            client.clone(),
            runtime.clone(),
            None,
            capture.generation,
            CancellationToken::new(),
            "default/test",
            trigger,
        )
    };
    let CheckOutcome::Start(mut plan) = check(TriggerKind::Retry).await else {
        panic!("fifth attempt must start");
    };
    assert_eq!(plan.attempts_used, 5);
    assert!(
        matches!(run_attempt(&plan).await, AttemptOutcome::Failed(Some(delay)) if delay == Duration::from_secs(76800))
    );
    plan.renewal_expiry = Some(SystemTime::now() + Duration::from_secs(2 * 3600));
    assert!(matches!(plan.retry_delay(), Some(delay) if (3590..=3600).contains(&delay.as_secs())));
    plan.renewal_expiry = Some(SystemTime::now() + Duration::from_secs(60));
    assert_eq!(plan.retry_delay(), Some(MIN_RENEWAL_DELAY));
    plan.renewal_expiry = None;
    assert_eq!(plan.retry_delay(), None);
    {
        let resource = source.lock();
        let status = &resource["status"];
        assert_eq!(status["phase"], "Failed");
        assert_eq!(status["certificateNotBefore"], "2025-01-01T00:00:00Z");
        assert_eq!(status["certificateNotAfter"], expiry);
        assert_eq!(status["secretName"], "certificate");
        assert_eq!(status["scheduler"]["attemptsUsed"], 5);
    }
    for trigger in [TriggerKind::Startup, TriggerKind::Resource] {
        assert!(
            matches!(check(trigger).await, CheckOutcome::Wait(delay, TriggerKind::Retry)
            if delay > Duration::from_secs(76000) && delay <= Duration::from_secs(76800))
        );
    }
    let past = "2020-01-01T00:00:00Z";
    source.lock()["status"]["scheduler"]["nextRetryAt"] = json!(past);
    source.lock()["status"]["lastFailureReason"] = json!(CertificateSecretConflict.to_string());
    assert!(matches!(check(TriggerKind::Startup).await, CheckOutcome::Idle));
    source.lock()["status"]["lastFailureReason"] = json!("temporary failure");
    source.lock()["status"]["secretName"] = json!("old-destination");
    assert!(matches!(check(TriggerKind::Startup).await, CheckOutcome::Idle));
    source.lock()["status"]["secretName"] = json!("certificate");
    let CheckOutcome::Start(plan) = check(TriggerKind::Startup).await else {
        panic!("a due renewal must resume before expiry");
    };
    assert_eq!(plan.attempts_used, 6);
    assert_eq!(plan.retry_delay(), Some(MAX_RENEWAL_DELAY));
    source.lock()["status"]["certificateNotAfter"] = json!(past);
    let CheckOutcome::Start(mut plan) = check(TriggerKind::Startup).await else {
        panic!("interrupted renewal must resume even after expiry");
    };
    assert_eq!(plan.attempts_used, 7);
    assert_eq!(plan.retry_delay(), Some(MAX_RENEWAL_DELAY));
    plan.attempt.acme.spec.renewal.fail_backoff = "500ms".into();
    plan.attempts_used = 10;
    assert_eq!(plan.retry_delay(), Some(MAX_RENEWAL_DELAY));
}

#[tokio::test]
async fn http01_readiness_failure_clears_published_challenges_without_activation() {
    let _lock = ACME_TEST_MUTEX.lock().await;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let capture = NotificationCapture::install();
    let mut acme = test_acme();
    acme.metadata.resource_version = Some("10".into());
    let runtime = eligibility_runtime(&mut acme.clone());
    let source = json!(acme);
    let writes = Arc::new(Mutex::new(Vec::new()));
    let observed = writes.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            let source = source.clone();
            let observed = observed.clone();
            async move {
                if request.method() == http::Method::PATCH {
                    let patch: serde_json::Value =
                        serde_json::from_slice(&request.into_body().collect_bytes().await.unwrap()).unwrap();
                    observed.lock().push(patch["status"]["activeChallenges"].clone());
                }
                Ok::<_, Infallible>(test_api_response(200, source))
            }
        }),
        "default",
    );
    let api = Api::namespaced(client.clone(), "default");
    let attempt = test_attempt(client, acme, runtime, capture.generation);
    let guard = ChallengeGuard {
        attempt: &attempt,
        expire_at: u64::MAX,
    };
    // Unrequested CA identifier fails locally, without dialing a real network.
    let challenges = [ActiveHttpChallenge {
        domain: "other.example.com".into(),
        token: "test-token".into(),
        key_authorization: "test-authorization".into(),
        expire_at: guard.expire_at,
    }];
    let error = with_http01_challenges(&attempt, &api, "test", &challenges, &guard, async {
        panic!("activation must not be polled")
    })
    .await
    .err()
    .unwrap();
    let reason = format!("{error:#}");
    assert!(reason.contains("Invalid HTTP-01 challenge"), "{reason}");
    assert!(!reason.contains("test-token") && !reason.contains("test-authorization"));
    assert_eq!(*writes.lock(), [json!(challenges), json!([])]);
    assert!(!attempt.certificate_issued.load(Ordering::Acquire));
}

#[tokio::test]
async fn incomplete_http01_activation_keeps_challenges_available_for_the_ca() {
    struct TestCa {
        notifications: Arc<Mutex<Vec<String>>>,
        reset_on: &'static str,
    }

    fn challenge(name: &str, status: &str) -> serde_json::Value {
        json!({
            "type": "http-01",
            "url": format!("https://ca.example/challenge/{name}"),
            "token": format!("token-{name}"),
            "status": status,
        })
    }

    impl instant_acme::HttpClient for TestCa {
        fn request(
            &self,
            request: http::Request<instant_acme::BodyWrapper<bytes::Bytes>>,
        ) -> Pin<Box<dyn Future<Output = Result<instant_acme::BytesResponse, instant_acme::Error>> + Send>> {
            let notifications = self.notifications.clone();
            let reset_on = self.reset_on;
            Box::pin(async move {
                let path = request.uri().path();
                let (location, body) = match path {
                    "/directory" => (
                        None,
                        json!({
                            "newNonce": "https://ca.example/nonce",
                            "newAccount": "https://ca.example/new-account",
                            "newOrder": "https://ca.example/new-order",
                        }),
                    ),
                    "/nonce" => (None, json!(null)),
                    "/new-account" => (Some("https://ca.example/account"), json!({})),
                    "/new-order" => (
                        Some("https://ca.example/order"),
                        json!({
                            "status": "pending",
                            "authorizations": ["https://ca.example/auth/a", "https://ca.example/auth/b"],
                            "finalize": "https://ca.example/finalize",
                        }),
                    ),
                    "/auth/a" | "/auth/b" => {
                        let name = path.rsplit('/').next().unwrap();
                        (
                            None,
                            json!({
                                "identifier": {"type": "dns", "value": format!("{name}.example.com")},
                                "status": "pending",
                                "challenges": [challenge(name, "pending")],
                            }),
                        )
                    }
                    "/challenge/a" | "/challenge/b" => {
                        let name = path.rsplit('/').next().unwrap();
                        notifications.lock().push(name.into());
                        if name == reset_on {
                            return Err(instant_acme::Error::Other(Box::new(std::io::Error::new(
                                std::io::ErrorKind::ConnectionReset,
                                "test CA connection reset",
                            ))));
                        }
                        (None, challenge(name, "processing"))
                    }
                    _ => panic!("unexpected CA request {path}"),
                };
                let mut response = test_api_response(200, body);
                response
                    .headers_mut()
                    .insert("replay-nonce", "test-nonce".parse().unwrap());
                if let Some(location) = location {
                    response
                        .headers_mut()
                        .insert(http::header::LOCATION, location.parse().unwrap());
                }
                Ok(response.into())
            })
        }
    }

    let _lock = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let mut acme = test_acme();
    acme.spec.domains = vec!["a.example.com".into(), "b.example.com".into()];
    let edgion_resources::resources::edgion_acme::AcmeChallenge::Http01 {
        wait_instead_of_self_check,
        ..
    } = &mut acme.spec.challenge;
    *wait_instead_of_self_check = Some("0s".into());
    acme.metadata.resource_version = Some("10".into());
    let runtime = eligibility_runtime(&mut acme.clone());
    let source = json!(acme);
    let published = Arc::new(Mutex::new(Vec::<ActiveHttpChallenge>::new()));
    let recorded = published.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            let source = source.clone();
            let recorded = recorded.clone();
            async move {
                if request.method() == http::Method::PATCH {
                    let patch: serde_json::Value =
                        serde_json::from_slice(&request.into_body().collect_bytes().await.unwrap()).unwrap();
                    *recorded.lock() = serde_json::from_value(patch["status"]["activeChallenges"].clone()).unwrap();
                }
                Ok::<_, Infallible>(test_api_response(200, source))
            }
        }),
        "default",
    );
    let api = Api::namespaced(client.clone(), "default");
    for (reset_on, expected_notifications) in [("a", &["a"][..]), ("b", &["a", "b"][..])] {
        published.lock().clear();
        let notifications = Arc::new(Mutex::new(Vec::new()));
        let (account, _) = instant_acme::Account::builder_with_http(Box::new(TestCa {
            notifications: notifications.clone(),
            reset_on,
        }))
        .create(
            &instant_acme::NewAccount {
                contact: &[],
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            "https://ca.example/directory".into(),
            None,
        )
        .await
        .unwrap();
        let attempt = test_attempt(client.clone(), acme.clone(), runtime.clone(), capture.generation);
        let error = execute_http01_flow(&attempt, &api, "test", &AcmeClient::from_account(account), &acme)
            .await
            .err()
            .expect("CA notification must fail");
        let reason = format!("{error:#}");
        assert!(reason.contains("test CA connection reset"), "{reason}");
        assert_eq!(notifications.lock().as_slice(), expected_notifications);
        let published = published.lock();
        let first = published
            .iter()
            .find(|challenge| challenge.domain == "a.example.com")
            .expect("the CA can still request the first challenge after a notification response is lost");
        assert_eq!(first.token, "token-a");
        assert!(first.key_authorization.starts_with("token-a."));
        assert!(first.expire_at > SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs());
        assert!(!attempt.certificate_issued.load(Ordering::Acquire));
    }
}

#[tokio::test]
async fn retired_attempt_cannot_publish_challenges_or_failure() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let acme = test_acme();
    let runtime = eligibility_runtime(&mut acme.clone());
    let mut replacement = acme.clone();
    replacement.metadata.uid = Some("replacement".into());
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            assert_eq!(request.method(), http::Method::GET, "retired attempt must not write");
            let body = serde_json::to_vec(&replacement).unwrap();
            async move {
                Ok::<_, Infallible>(
                    Response::builder()
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
            }
        }),
        "default",
    );
    let api = Api::namespaced(client.clone(), "default");
    let attempt = test_attempt(client, acme, runtime, capture.generation);
    let challenges = [ActiveHttpChallenge {
        domain: "example.com".into(),
        token: "test-token".into(),
        key_authorization: "test-authorization".into(),
        expire_at: 600,
    }];
    assert!(patch_active_challenges(&api, &attempt, "test", Some(&challenges))
        .await
        .is_err());
    assert!(patch_active_challenges(&api, &attempt, "test", None).await.is_err());
    assert!(
        update_acme_status(&api, &attempt, "test", AcmeCertPhase::Failed, |_| {})
            .await
            .is_err()
    );
}

#[tokio::test]
async fn admitted_attempt_survives_gateway_republication_but_rejects_a_new_listener_selection() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let acme = test_acme();
    let mut processed = acme.clone();
    let runtime = eligibility_runtime(&mut processed);
    let client = Client::new(
        service_fn({
            let acme = acme.clone();
            move |_request: http::Request<Body>| {
                let body = serde_json::to_vec(&acme).unwrap();
                async move {
                    Ok::<_, Infallible>(
                        Response::builder()
                            .header(http::header::CONTENT_TYPE, "application/json")
                            .body(Body::from(body))
                            .unwrap(),
                    )
                }
            }
        }),
        "default",
    );
    let attempt = test_attempt(client.clone(), acme.clone(), runtime.clone(), capture.generation);

    let api = Api::namespaced(client, "default");
    let mut gateway = test_gateway();
    gateway.metadata.generation = Some(2);
    publish_test_gateway(&runtime, gateway.clone());
    assert!(attempt.current_resource_typed(&api).await.is_ok());

    gateway.spec.listeners.as_mut().unwrap()[0].port = 8080;
    publish_test_gateway(&runtime, gateway);
    assert!(matches!(
        attempt.current_resource_typed(&api).await,
        Err(AttemptAuthorityError::Uncertain(_))
    ));
    processed.spec.resolved_listener_attachments =
        Some(resolve_acme_listener_attachments(&processed, &runtime).expect("replacement listener must resolve"));
    let replacement_acme = Arc::new(ResourceProcessor::<EdgionAcme>::new(
        "EdgionAcme",
        8,
        Arc::new(NoopAcmeHandler),
        runtime.clone(),
    ));
    replacement_acme.save(processed);
    runtime.processor_registry.register(replacement_acme);

    assert!(matches!(
        attempt.current_resource_typed(&api).await,
        Err(AttemptAuthorityError::Lost(_))
    ));
}

#[tokio::test]
async fn short_leaf_publication_and_startup_agree_on_the_next_check() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let mut acme = test_acme();
    acme.metadata.resource_version = Some("10".into());
    acme.spec.auto_edgion_tls.enabled = false;
    let runtime = eligibility_runtime(&mut acme.clone());
    let source = Arc::new(Mutex::new(serde_json::to_value(&acme).unwrap()));
    let server = source.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            let server = server.clone();
            async move {
                let (parts, body) = request.into_parts();
                let mut code = 200;
                let value = match parts.method {
                    http::Method::GET if parts.uri.path().ends_with("/secrets/certificate") => {
                        code = 404;
                        json!({"apiVersion":"v1","kind":"Status","status":"Failure","code":404,"reason":"NotFound","message":"absent"})
                    }
                    http::Method::GET => server.lock().clone(),
                    http::Method::POST => serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap(),
                    http::Method::PATCH => {
                        let patch: serde_json::Value =
                            serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap();
                        let mut current = server.lock();
                        if patch["status"]["phase"] == "Ready" {
                            current["status"] = patch["status"].clone();
                        } else {
                            assert_eq!(patch["status"], json!({}));
                        }
                        current.clone()
                    }
                    other => panic!("unexpected method {other}"),
                };
                Ok::<_, Infallible>(
                    Response::builder()
                        .status(code)
                        .body(Body::from(value.to_string().into_bytes()))
                        .unwrap(),
                )
            }
        }),
        "default",
    );
    let api = Api::namespaced(client.clone(), "default");
    let attempt = test_attempt(client.clone(), acme, runtime.clone(), capture.generation);
    let certificate = AcmeCertificateResult {
        certificate_pem: test_leaf_pem(4),
        private_key_pem: Zeroizing::new("test key".into()),
    };
    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        finish_issued_attempt(&api, &attempt, "test", certificate, "account"),
    )
    .await
    .unwrap()
    .unwrap();
    let AttemptOutcome::Success(first) = outcome else {
        panic!("expected publication")
    };
    assert!((7100..=7200).contains(&first.as_secs()));
    assert!(source.lock()["status"]["certificateNotBefore"].is_string());
    let recovered = check_resource(
        client,
        runtime,
        None,
        capture.generation,
        CancellationToken::new(),
        "default/test",
        TriggerKind::Startup,
    )
    .await;
    let CheckOutcome::Wait(delay, TriggerKind::Renewal) = recovered else {
        panic!("expected renewal timer")
    };
    assert!((7100..=7200).contains(&delay.as_secs()));
}

#[tokio::test]
async fn unusable_leaf_exits_publication_without_writing_a_secret() {
    let acme = test_acme();
    let runtime = eligibility_runtime(&mut acme.clone());
    async fn unexpected_io(_: http::Request<Body>) -> std::result::Result<Response<Body>, Infallible> {
        panic!("unusable certificate must be rejected before IO")
    }
    let client = Client::new(service_fn(unexpected_io), "default");
    let api = Api::namespaced(client.clone(), "default");
    let attempt = test_attempt(client, acme, runtime, 0);
    for pem in [test_leaf_pem(-1), "invalid".to_string()] {
        let certificate = AcmeCertificateResult {
            certificate_pem: pem,
            private_key_pem: Zeroizing::new("test key".into()),
        };
        let result = finish_issued_attempt(&api, &attempt, "test", certificate, "account").await;
        assert!(matches!(result, Err(error) if error.is::<UnusableCertificate>()));
    }
}

#[tokio::test]
async fn ready_recovery_clears_stale_scheduler_checkpoint() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let mut acme = test_acme();
    acme.metadata.resource_version = Some("10".into());
    let runtime = eligibility_runtime(&mut acme.clone());
    acme.status = Some(EdgionAcmeStatus {
        phase: AcmeCertPhase::Ready,
        certificate_not_before: Some("2026-01-01T00:00:00Z".into()),
        certificate_not_after: Some("2099-01-01T00:00:00Z".into()),
        scheduler: Some(AcmeSchedulerStatus {
            observed_generation: 1,
            attempt_id: Some("completed-attempt".into()),
            attempts_used: 4,
            attempt_started_at: Some("2026-01-01T00:00:00Z".into()),
            next_retry_at: Some("2098-01-01T00:00:00Z".into()),
        }),
        ..Default::default()
    });
    let patches = Arc::new(Mutex::new(Vec::new()));
    let recorded = patches.clone();
    let response_acme = acme.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            let recorded = recorded.clone();
            let response_acme = response_acme.clone();
            async move {
                let (parts, body) = request.into_parts();
                if parts.method == http::Method::PATCH {
                    let bytes = body.collect_bytes().await.unwrap();
                    let patch = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap();
                    recorded.lock().push(patch);
                }
                Ok::<_, Infallible>(
                    Response::builder()
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Body::from(serde_json::to_vec(&response_acme).unwrap()))
                        .unwrap(),
                )
            }
        }),
        "default",
    );
    let outcome = check_resource(
        client,
        runtime,
        None,
        capture.generation,
        CancellationToken::new(),
        "default/test",
        TriggerKind::Startup,
    )
    .await;
    assert!(matches!(outcome, CheckOutcome::Wait(_, TriggerKind::Renewal)));
    let patches = patches.lock();
    assert_eq!(patches.len(), 1);
    // JSON indexing returns null for both absent and explicitly null fields;
    // only omission removes the SSA-owned checkpoint without a schema error.
    assert_eq!(patches[0]["status"], serde_json::json!({}));
    assert_eq!(patches[0]["metadata"]["resourceVersion"], "10");
    assert_eq!(patches[0]["metadata"]["uid"], acme.metadata.uid.unwrap());
}

#[tokio::test]
async fn terminating_resource_does_not_start_an_attempt() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let mut acme = test_acme();
    acme.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
        k8s_openapi::jiff::Timestamp::now(),
    ));
    let runtime = eligibility_runtime(&mut acme.clone());
    let reads = Arc::new(AtomicU64::new(0));
    let read_count = reads.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            assert_eq!(request.method(), http::Method::GET);
            read_count.fetch_add(1, Ordering::SeqCst);
            let body = serde_json::to_vec(&acme).unwrap();
            async move {
                Ok::<_, Infallible>(
                    Response::builder()
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
            }
        }),
        "default",
    );
    let outcome = check_resource(
        client,
        runtime,
        None,
        capture.generation,
        CancellationToken::new(),
        "default/test",
        TriggerKind::Resource,
    )
    .await;
    assert!(matches!(outcome, CheckOutcome::Deleted));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn resource_get_classifies_not_found_and_transient_failure() {
    for (code, deleted) in [(404, true), (503, false)] {
        let client = Client::new(
            service_fn(move |_request: http::Request<Body>| async move {
                Ok::<_, Infallible>(
                    Response::builder()
                        .status(code)
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "apiVersion": "v1",
                                "kind": "Status",
                                "status": "Failure",
                                "message": "test read failure",
                                "reason": if code == 404 { "NotFound" } else { "Unavailable" },
                                "code": code,
                            })
                            .to_string()
                            .into_bytes(),
                        ))
                        .unwrap(),
                )
            }),
            "default",
        );
        let trigger = if code == 503 {
            TriggerKind::Admin
        } else {
            TriggerKind::Startup
        };
        let outcome = check_resource(
            client,
            Arc::new(ControllerRuntime::default()),
            None,
            1,
            CancellationToken::new(),
            "default/test",
            trigger,
        )
        .await;
        assert_eq!(matches!(&outcome, CheckOutcome::Deleted), deleted, "HTTP {code}");
        assert_eq!(
            matches!(&outcome, CheckOutcome::Recheck(delay, retry_trigger)
                    if *delay == CONTROL_PLANE_RECHECK_DELAY && *retry_trigger == trigger),
            !deleted,
            "HTTP {code}"
        );
    }
}

#[tokio::test]
async fn startup_scan_lists_only_configured_namespaces() {
    let paths = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&paths);
    let service = service_fn(move |request: http::Request<Body>| {
        let captured = Arc::clone(&captured);
        async move {
            captured.lock().push(request.uri().path().to_string());
            Ok::<_, Infallible>(empty_acme_list())
        }
    });

    let client = Client::new(service, "default");
    let items = list_acme_resources(
        client,
        &["team-a".into(), "team-b".into()],
        &kube::api::ListParams::default(),
    )
    .await
    .expect("namespace-scoped lists must succeed");

    assert!(items.is_empty());
    assert_eq!(
        *paths.lock(),
        vec![
            "/apis/edgion.io/v1/namespaces/team-a/edgionacmes",
            "/apis/edgion.io/v1/namespaces/team-b/edgionacmes"
        ]
    );
}

// ================================================================
// exponential_backoff
// ================================================================

#[test]
fn test_exponential_backoff_sequence() {
    for (attempt, seconds) in [300, 1200, 4800, 19200, 76800].into_iter().enumerate() {
        assert_eq!(
            exponential_backoff(Duration::from_secs(300), attempt as u32),
            Duration::from_secs(seconds)
        );
    }
    assert_eq!(
        exponential_backoff(Duration::from_millis(500), 1),
        Duration::from_secs(2)
    );
}

#[test]
fn test_exponential_backoff_saturates() {
    // Very large attempt should not overflow (saturating_pow + saturating_mul)
    let result = exponential_backoff(Duration::from_secs(300), 100);
    assert!(result.as_secs() > 0); // Should not be zero/wrap
}

#[test]
fn issuance_eligibility_missing_owner_does_not_start_transient_retry() {
    use crate::conf_mgr::sync_runtime::resource_processor::status_ownership::KubernetesStatusIdentity;
    let raw = test_acme();
    let runtime = ControllerRuntime::default();
    runtime.set_status_identity(KubernetesStatusIdentity {
        controller_name: "example.com/controller".into(),
    });
    assert_eq!(
        evaluate_issuance_eligibility(&raw, "default/test-acme", &runtime),
        EligibilityDecision::AuthoritativelyIneligible
    );
}

#[tokio::test]
async fn unsupported_secret_targets_block_eligibility_and_all_secret_api_calls() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    for eab_target in [false, true] {
        for (group, kind) in [
            (Some("example.io"), None),
            (Some("core"), Some("Secret")),
            (None, Some("ConfigMap")),
            (None, Some("secret")),
            (None, Some("")),
        ] {
            let mut processed = test_acme();
            let runtime = eligibility_runtime(&mut processed);
            let mut raw = processed.clone();
            raw.spec.external_account_binding = Some(AcmeExternalAccountBinding {
                key_id: "public-id".to_string(),
                key_secret_ref: SecretObjectReference {
                    group: None,
                    kind: None,
                    name: "eab".to_string(),
                    namespace: None,
                },
            });
            let reference = if eab_target {
                &mut raw.spec.external_account_binding.as_mut().unwrap().key_secret_ref
            } else {
                &mut raw.spec.private_key_secret_ref
            };
            reference.group = group.map(str::to_string);
            reference.kind = kind.map(str::to_string);
            // Even apparently eligible processed conditions cannot authorize
            // unsupported metadata on the current source object.
            assert_eq!(
                evaluate_issuance_eligibility(&raw, "default/test", &runtime),
                EligibilityDecision::AuthoritativelyIneligible
            );
            let calls = Arc::new(AtomicU64::new(0));
            let captured = calls.clone();
            let client = Client::new(
                service_fn(move |_: http::Request<Body>| {
                    captured.fetch_add(1, Ordering::Relaxed);
                    async { Ok::<_, Infallible>(test_api_response(500, json!({}))) }
                }),
                "default",
            );
            let attempt = test_attempt(client.clone(), raw.clone(), runtime, 0);
            let expected_field = if eab_target {
                "externalAccountBinding.keySecretRef"
            } else {
                "privateKeySecretRef"
            };
            let error = get_or_create_acme_account(&attempt).await.err().unwrap();
            assert!(error.to_string().starts_with(expected_field));
            let error = fetch_eab_hmac(&client, &raw).await.unwrap_err();
            assert!(error.to_string().starts_with(expected_field));
            assert_eq!(
                calls.load(Ordering::Relaxed),
                0,
                "invalid targets must fail before reads, writes, or registration"
            );
        }
    }
}

#[tokio::test]
async fn eab_secret_defaults_and_explicit_core_targets_keep_the_secret_lookup() {
    for (group, kind) in [
        (None, None),
        (Some(""), None),
        (None, Some("Secret")),
        (Some(""), Some("Secret")),
    ] {
        let mut raw = test_acme();
        raw.spec.external_account_binding = Some(AcmeExternalAccountBinding {
            key_id: "public-id".to_string(),
            key_secret_ref: SecretObjectReference {
                group: group.map(str::to_string),
                kind: kind.map(str::to_string),
                name: "eab".to_string(),
                namespace: None,
            },
        });
        raw.spec.private_key_secret_ref.group = group.map(str::to_string);
        raw.spec.private_key_secret_ref.kind = kind.map(str::to_string);
        let mut processed = raw.clone();
        let runtime = eligibility_runtime(&mut processed);
        assert_eq!(
            evaluate_issuance_eligibility(&raw, "default/test", &runtime),
            EligibilityDecision::Eligible(processed.spec.resolved_listener_attachments.unwrap())
        );
        let calls = Arc::new(AtomicU64::new(0));
        let captured = calls.clone();
        let client = Client::new(
            service_fn(move |request: http::Request<Body>| {
                assert_eq!(request.uri().path(), "/api/v1/namespaces/default/secrets/eab");
                captured.fetch_add(1, Ordering::Relaxed);
                async {
                    Ok::<_, Infallible>(test_api_response(
                        200,
                        json!({
                            "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "eab", "namespace": "default"},
                            "data": {"hmacKey": "dGVzdC1rZXk="}
                        }),
                    ))
                }
            }),
            "default",
        );
        assert_eq!(
            fetch_eab_hmac(&client, &raw).await.unwrap().as_deref(),
            Some("test-key")
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        raw.spec.external_account_binding = None;
        assert_eq!(fetch_eab_hmac(&client, &raw).await.unwrap(), None);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn issuance_eligibility_requires_matching_source_and_live_listeners() {
    let raw = test_acme();
    let mut processed = raw.clone();
    let runtime = eligibility_runtime(&mut processed);
    assert_eq!(
        evaluate_issuance_eligibility(&raw, "default/test", &runtime),
        EligibilityDecision::Eligible(processed.spec.resolved_listener_attachments.unwrap())
    );

    let mut replaced_raw = raw.clone();
    replaced_raw.metadata.uid = Some("uid-2".to_string());
    assert_eq!(
        evaluate_issuance_eligibility(&replaced_raw, "default/test", &runtime),
        EligibilityDecision::Transient
    );

    let missing = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        8,
        Arc::new(NoopGatewayHandler),
        runtime.clone(),
    ));
    runtime.processor_registry.register(missing);
    assert_eq!(
        evaluate_issuance_eligibility(&raw, "default/test", &runtime),
        EligibilityDecision::Transient,
        "a projected-Gateway publication gap must retain a convergence check"
    );

    let mut no_http_gateway = test_gateway();
    let listener = no_http_gateway
        .spec
        .listeners
        .as_mut()
        .and_then(|listeners| listeners.first_mut())
        .expect("test Gateway listener must exist");
    listener.protocol = "HTTPS".to_string();
    listener.port = 443;
    let no_http = Arc::new(ResourceProcessor::<Gateway>::new(
        "Gateway",
        8,
        Arc::new(NoopGatewayHandler),
        runtime.clone(),
    ));
    no_http.save(no_http_gateway);
    runtime.processor_registry.register(no_http);
    assert_eq!(
        evaluate_issuance_eligibility(&raw, "default/test", &runtime),
        EligibilityDecision::AuthoritativelyIneligible,
        "a live non-HTTP selection is an authoritative invalid result"
    );
}

#[tokio::test]
async fn issuance_eligibility_rejects_current_false_condition() {
    let raw = test_acme();
    let mut processed = raw.clone();
    let runtime = eligibility_runtime(&mut processed);
    let status = processed.spec.current_status.get_or_insert_with(Default::default);
    status
        .conditions
        .retain(|condition| condition.type_ != condition_types::RESOLVED_REFS);
    status.conditions.push(condition_false(
        condition_types::RESOLVED_REFS,
        condition_reasons::NO_MATCHING_PARENT,
        "No HTTP listener",
        processed.metadata.generation,
    ));
    let replacement = Arc::new(ResourceProcessor::<EdgionAcme>::new(
        "EdgionAcme",
        8,
        Arc::new(NoopAcmeHandler),
        runtime.clone(),
    ));
    replacement.save(processed);
    runtime.processor_registry.register(replacement);
    assert_eq!(
        evaluate_issuance_eligibility(&raw, "default/test", &runtime),
        EligibilityDecision::AuthoritativelyIneligible
    );
}

// ================================================================
// parse_resource_key
// ================================================================

#[test]
fn test_parse_resource_key_normal() {
    let (ns, name) = parse_resource_key("default/my-acme");
    assert_eq!(ns, "default");
    assert_eq!(name, "my-acme");
}

#[test]
fn test_parse_resource_key_with_slash_in_name() {
    // splitn(2, '/') means only split on the first '/'
    let (ns, name) = parse_resource_key("ns/name/with/slashes");
    assert_eq!(ns, "ns");
    assert_eq!(name, "name/with/slashes");
}

#[test]
fn test_parse_resource_key_no_namespace() {
    let (ns, name) = parse_resource_key("just-a-name");
    assert_eq!(ns, "default");
    assert_eq!(name, "just-a-name");
}

// ================================================================
// Renewal scheduling
#[test]
fn renewal_uses_actual_lifetime_and_optional_minimum() {
    let mut acme = test_acme();
    let start = "2026-01-01T00:00:00Z";
    let issued = parse_rfc3339_system_time(start).unwrap();
    for (days, floor, lead_days) in [
        (90, None, 30),
        (6, None, 2),
        (21, Some("336h"), 14),
        (90, Some("336h"), 30),
        (6, Some("144h"), 2),
        (6, Some("336h"), 2),
    ] {
        acme.spec.renewal.renew_before = floor.map(str::to_owned);
        let expiry = issued + Duration::from_secs(86_400 * days);
        let at = renewal_time(&acme, Some(start), Some(start), expiry);
        assert_eq!(at, expiry - Duration::from_secs(86_400 * lead_days));
        assert_eq!(renewal_delay(&acme, at, issued), Duration::from_secs(86400));
    }
}

#[test]
fn renewal_minimum_cannot_force_repeated_orders_just_after_publication() {
    let mut acme = test_acme();
    let start = "2026-01-01T00:00:00Z";
    let issued = parse_rfc3339_system_time(start).unwrap();
    for (hours, floor, wait_hours) in [(721, "720h", 24), (144, "143h59m", 24), (6, "5h59m", 2)] {
        acme.spec.renewal.renew_before = Some(floor.into());
        let expiry = issued + Duration::from_secs(3600 * hours);
        assert_eq!(
            renewal_time(&acme, Some(start), Some(start), expiry),
            issued + Duration::from_secs(3600 * wait_hours)
        );
    }
}

#[test]
fn short_certificate_deadline_survives_rechecks_and_delayed_publication() {
    let acme = test_acme();
    let start = "2026-01-01T00:00:00Z";
    let issued = parse_rfc3339_system_time(start).unwrap();
    let expiry = issued + Duration::from_secs(6 * 3600);
    let at = renewal_time(&acme, Some(start), Some(start), expiry);
    assert_eq!(renewal_delay(&acme, at, issued), Duration::from_secs(14400));
    assert_eq!(
        renewal_delay(&acme, at, at - Duration::from_secs(1)),
        Duration::from_secs(1)
    );
    assert_eq!(renewal_delay(&acme, at, at), Duration::ZERO);
    // Checkpoint cleanup recovered two minutes before expiry.
    assert_eq!(
        renewal_delay(&acme, at, expiry - Duration::from_secs(120)),
        Duration::ZERO
    );
    assert_eq!(renewal_delay(&acme, at, expiry), Duration::ZERO);
    assert_eq!(renewal_time(&acme, None, Some(start), expiry), at);
    assert_eq!(renewal_time(&acme, Some("invalid"), Some(start), expiry), at);
    assert!(renewal_time(&acme, None, None, expiry) <= issued);
    let late = "2026-01-01T05:00:00Z";
    assert_eq!(
        renewal_time(&acme, Some(start), Some(late), expiry),
        expiry - Duration::from_secs(20 * 60)
    );
}

#[test]
fn delayed_publication_still_honors_a_usable_minimum() {
    let mut acme = test_acme();
    let start = "2026-01-01T00:00:00Z";
    let expiry = parse_rfc3339_system_time(start).unwrap() + Duration::from_secs(90 * 86_400);
    let published = format_rfc3339(expiry - Duration::from_secs(21 * 86_400));
    for (floor, expected) in [("336h", 14), ("504h", 7)] {
        acme.spec.renewal.renew_before = Some(floor.into());
        assert_eq!(
            renewal_time(&acme, Some(start), Some(&published), expiry),
            expiry - Duration::from_secs(expected * 86_400)
        );
    }
}

// ================================================================
// timer generation isolation
// ================================================================

/// A timer scheduled by one ACME service generation must not enqueue into a
/// later generation after a stop/restart. All assertions live in a single
/// test because they mutate the `ACME_SERVICE` global; splitting them would
/// let the cases race against each other.
#[tokio::test]
async fn test_service_generation_sender_isolation() {
    // Serialize against any other test that touches the global `ACME_SERVICE`
    // (e.g. the handler tests whose `after_publish` reaches `notify_resource_changed`
    // -> `get_sender()`), so a concurrent notify cannot clone the handle we
    // install below and enqueue a stray message into our receiver.
    let _guard = ACME_TEST_MUTEX.lock().await;

    // --- Generation 1 starts ---
    let (tx1, _rx1) = mpsc::channel::<AcmeCommand>(8);
    let gen1 = ACME_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    *ACME_SERVICE.lock() = Some(AcmeServiceHandle {
        tx: tx1,
        generation: gen1,
        cancel: CancellationToken::new(),
    });

    // A timer stamped with gen1 can enqueue while gen1 is running.
    assert!(get_sender_for_generation(gen1).is_some());
    assert_eq!(current_generation(), gen1);

    // --- Service stops (drops the handle) ---
    ACME_SERVICE.lock().take();
    assert!(get_sender_for_generation(gen1).is_none());
    assert_eq!(current_generation(), 0);

    // --- Generation 2 starts (re-election) ---
    let (tx2, mut rx2) = mpsc::channel::<AcmeCommand>(8);
    let gen2 = ACME_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    assert!(gen2 > gen1, "generations must be strictly increasing");
    *ACME_SERVICE.lock() = Some(AcmeServiceHandle {
        tx: tx2,
        generation: gen2,
        cancel: CancellationToken::new(),
    });

    // A stale gen1 timer must NOT see gen2's sender.
    assert!(get_sender_for_generation(gen1).is_none());
    // The current generation's timer still works.
    assert!(get_sender_for_generation(gen2).is_some());

    assert!(get_sender_for_generation(gen1).is_none());
    get_sender_for_generation(gen2)
        .unwrap()
        .send(AcmeCommand::StartupCheck {
            key: "default/live".to_string(),
        })
        .await
        .unwrap();
    let live = rx2.recv().await;
    assert!(matches!(live, Some(AcmeCommand::StartupCheck { key }) if key == "default/live"));

    // Cleanup global state.
    ACME_SERVICE.lock().take();
}

#[test]
fn scheduler_keeps_one_earliest_deadline_and_admin_pending() {
    let mut state = ResourceSchedule::default();
    state.set_deadline(Duration::from_secs(30), TriggerKind::Renewal);
    let first = state.deadline.unwrap().0;
    state.set_deadline(Duration::from_secs(60), TriggerKind::Retry);
    assert_eq!(state.deadline.unwrap().0, first);
    state.set_deadline(Duration::from_secs(1), TriggerKind::Eligibility);
    assert!(state.deadline.unwrap().0 < first);

    state.merge_pending(TriggerKind::Resource);
    state.merge_pending(TriggerKind::Admin);
    state.merge_pending(TriggerKind::Startup);
    assert_eq!(state.pending, Some(TriggerKind::Admin));
}

#[test]
fn admin_recheck_priority_survives_ordinary_notifications() {
    let mut waiting = ResourceSchedule::default();
    waiting.set_deadline(CONTROL_PLANE_RECHECK_DELAY, TriggerKind::Admin);
    assert_eq!(claim_trigger(&mut waiting, TriggerKind::Resource), TriggerKind::Admin);
    assert!(waiting.deadline.is_none());

    let mut completing = ResourceSchedule {
        busy: true,
        pending: Some(TriggerKind::Resource),
        ..Default::default()
    };
    completing.set_deadline(CONTROL_PLANE_RECHECK_DELAY, TriggerKind::Admin);
    completing.busy = false;
    let pending = completing.pending.take().unwrap();
    assert_eq!(claim_trigger(&mut completing, pending), TriggerKind::Admin);
}

#[test]
fn delete_completion_preserves_a_concurrent_recreate_notification() {
    let mut schedules = HashMap::from([(
        "default/test".to_string(),
        ResourceSchedule {
            busy: true,
            pending: Some(TriggerKind::Resource),
            ..Default::default()
        },
    )]);
    assert_eq!(
        take_deleted_pending(&mut schedules, "default/test"),
        Some(TriggerKind::Resource)
    );
    assert!(!schedules.contains_key("default/test"));
}

#[test]
fn persisted_retry_budget_resets_only_for_admin_or_new_generation() {
    let checkpoint = AcmeSchedulerStatus {
        observed_generation: 7,
        attempts_used: 4,
        ..Default::default()
    };
    assert_eq!(persisted_attempts(TriggerKind::Resource, 7, Some(&checkpoint)), 4);
    assert_eq!(persisted_attempts(TriggerKind::Startup, 7, Some(&checkpoint)), 4);
    assert_eq!(persisted_attempts(TriggerKind::Admin, 7, Some(&checkpoint)), 0);
    assert_eq!(persisted_attempts(TriggerKind::Resource, 8, Some(&checkpoint)), 0);
}

#[test]
fn test_parse_cert_info_invalid_pem() {
    let info = parse_cert_info("not a pem");
    assert!(info.serial.is_none());
    assert!(info.not_after.is_none());
}

#[test]
fn test_parse_cert_info_valid_self_signed() {
    // Generate a self-signed cert for testing
    let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["test.example.com".to_string()]).unwrap();
    let expected_start = params.not_before.unix_timestamp();
    // X.509's final four-digit timestamp lies beyond Jiff Timestamp::MAX.
    params.not_after = ::time::OffsetDateTime::from_unix_timestamp(253_402_300_799).unwrap();
    let cert = params.self_signed(&key_pair).unwrap();
    let pem = cert.pem();

    let info = parse_cert_info(&pem);
    assert!(info.serial.is_some(), "Should have serial");
    assert_eq!(
        info.not_before.unwrap().parse::<jiff::Timestamp>().unwrap().as_second(),
        expected_start
    );
    assert!(info.not_after.is_some(), "Should have not_after");

    // Certificate validity is persisted in the canonical UTC seconds shape.
    let not_after_str = info.not_after.unwrap();
    assert_eq!(not_after_str, "9999-12-31T23:59:59Z");
    let expiry = parse_rfc3339_system_time(&not_after_str).unwrap();
    assert_eq!(expiry, UNIX_EPOCH + Duration::from_secs(253_402_300_799));
    assert_eq!(
        renewal_time(&test_acme(), Some("9999-12-31T17:59:59Z"), None, expiry),
        expiry - Duration::from_secs(2 * 3600)
    );
}

#[tokio::test]
async fn actual_acme_api_fields_reject_wrong_material_before_decoding_or_registration() {
    for eab in [false, true] {
        for (name, namespace) in [
            (Some("decoy"), Some("default")),
            (None, Some("default")),
            (Some("account"), None),
            (Some("account"), Some("other")),
        ] {
            let mut raw = test_acme();
            raw.spec.external_account_binding = Some(AcmeExternalAccountBinding {
                key_id: "id".into(),
                key_secret_ref: SecretObjectReference {
                    name: "account".into(),
                    namespace: None,
                    group: None,
                    kind: None,
                },
            });
            let runtime = eligibility_runtime(&mut raw.clone());
            let calls = Arc::new(AtomicU64::new(0));
            let captured = calls.clone();
            let client = Client::new(
                service_fn(move |request: http::Request<Body>| {
                    assert_eq!(request.method(), http::Method::GET);
                    assert_eq!(request.uri().path(), "/api/v1/namespaces/default/secrets/account");
                    captured.fetch_add(1, Ordering::Relaxed);
                    async move {
                        Ok::<_, Infallible>(test_api_response(
                            200,
                            json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":name,"namespace":namespace},"data":{"accountCredentials":"aW52YWxpZA==","hmacKey":"aW52YWxpZA=="}}),
                        ))
                    }
                }),
                "default",
            );
            let error = if eab {
                fetch_eab_hmac(&client, &raw).await.unwrap_err()
            } else {
                let attempt = test_attempt(client, raw, runtime, 0);
                get_or_create_acme_account(&attempt).await.err().unwrap()
            };
            assert!(error.to_string().contains("does not match its declared reference"));
            assert_eq!(calls.load(Ordering::Relaxed), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn actual_account_persistence_rejects_initial_and_refreshed_target_mismatch() {
    let _lock = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    for refreshed_mismatch in [false, true] {
        let acme = test_acme();
        let runtime = eligibility_runtime(&mut acme.clone());
        let patches = Arc::new(AtomicU64::new(0));
        let captured = patches.clone();
        let response_acme = acme.clone();
        let client = Client::new(
            service_fn(move |request: http::Request<Body>| {
                let captured = captured.clone();
                let response_acme = response_acme.clone();
                async move {
                    if request.uri().path().contains("/edgionacmes/") {
                        return Ok::<_, Infallible>(test_api_response(
                            200,
                            serde_json::to_value(response_acme).unwrap(),
                        ));
                    }
                    assert_eq!(request.uri().path(), "/api/v1/namespaces/default/secrets/account");
                    if request.method() == http::Method::PATCH {
                        captured.fetch_add(1, Ordering::Relaxed);
                        return Ok(test_api_response(
                            409,
                            json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"Conflict","code":409}),
                        ));
                    }
                    Ok(test_api_response(
                        200,
                        json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":"decoy","namespace":"default","uid":"account-uid","resourceVersion":"11"},"data":{"accountCredentials":"aW52YWxpZA=="}}),
                    ))
                }
            }),
            "default",
        );
        let attempt = test_attempt(client, acme, runtime, capture.generation);
        let snapshot: Secret = serde_json::from_value(json!({"metadata":{"name":if refreshed_mismatch {"account"} else {"decoy"},"namespace":"default","uid":"account-uid","resourceVersion":"10"}})).unwrap();
        let error = persist_registered_account(&attempt, snapshot, &Zeroizing::new("new credentials".into()))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("does not match its declared reference"));
        assert_eq!(patches.load(Ordering::Relaxed), u64::from(refreshed_mismatch));
    }
}

#[tokio::test(start_paused = true)]
async fn certificate_create_race_rechecks_ownership_then_retries_only_failed_status() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    let capture = NotificationCapture::install();
    let mut acme = test_acme();
    acme.metadata.resource_version = Some("11".into());
    let runtime = eligibility_runtime(&mut acme.clone());
    let source = serde_json::to_value(&acme).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let client = Client::new(
        service_fn(move |request: http::Request<Body>| {
            let source = source.clone();
            let recorded = recorded.clone();
            async move {
                let (parts, body) = request.into_parts();
                let path = parts.uri.path();
                let issuer = "/apis/edgion.io/v1/namespaces/default/edgionacmes/test";
                if parts.method == http::Method::GET && path == issuer {
                    return Ok::<_, Infallible>(Response::new(Body::from(source.to_string().into_bytes())));
                }
                let step = {
                    let mut calls = recorded.lock();
                    calls.push((parts.method, path.to_string()));
                    calls.len()
                };
                let (code, value) = match step {
                    1 => (404, json!({"reason":"NotFound"})),
                    2 => (409, json!({"reason":"AlreadyExists"})),
                    3 => (
                        200,
                        json!({
                            "apiVersion":"v1","kind":"Secret","type":"kubernetes.io/tls",
                            "metadata":{"namespace":"default","name":"certificate","uid":"concurrent",
                                "resourceVersion":"22","labels":{"edgion.io/managed-by":"acme","edgion.io/acme-resource":"test"},
                                "annotations":{"edgion.io/acme-resource-uid":"other-uid"}}
                        }),
                    ),
                    4 | 5 => {
                        let patch: serde_json::Value =
                            serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap();
                        assert_eq!(patch["status"]["phase"], "Failed");
                        assert_eq!(
                            patch["status"]["lastFailureReason"],
                            CertificateSecretConflict.to_string()
                        );
                        if step == 4 {
                            (503, json!({"reason":"ServiceUnavailable"}))
                        } else {
                            (200, source)
                        }
                    }
                    _ => panic!("unexpected publication operation"),
                };
                let value = if code == 200 {
                    value
                } else {
                    json!({"apiVersion":"v1","kind":"Status","status":"Failure","message":"test failure",
                        "code":code,"reason":value["reason"]})
                };
                Ok(Response::builder()
                    .status(code)
                    .body(Body::from(value.to_string().into_bytes()))
                    .unwrap())
            }
        }),
        "default",
    );
    let api = Api::namespaced(client.clone(), "default");
    let attempt = test_attempt(client, acme, runtime, capture.generation);
    let certificate = AcmeCertificateResult {
        certificate_pem: test_leaf_pem(4),
        private_key_pem: Zeroizing::new("private-sentinel".into()),
    };
    let outcome = tokio::time::timeout(
        CONTROL_PLANE_RECHECK_DELAY * 3,
        finish_issued_attempt(&api, &attempt, "test", certificate, "account-uri"),
    )
    .await
    .expect("publication must stop after persisting the conflict")
    .unwrap();
    assert!(matches!(outcome, AttemptOutcome::Failed(None)));
    let secret = "/api/v1/namespaces/default/secrets/certificate";
    let status = "/apis/edgion.io/v1/namespaces/default/edgionacmes/test/status";
    assert_eq!(
        *calls.lock(),
        vec![
            (http::Method::GET, secret.into()),
            (http::Method::POST, "/api/v1/namespaces/default/secrets".into()),
            (http::Method::GET, secret.into()),
            (http::Method::PATCH, status.into()),
            (http::Method::PATCH, status.into()),
        ]
    );
}

#[tokio::test]
async fn actual_generated_outputs_preserve_destinations_preflight_and_partial_write_boundaries() {
    let _guard = ACME_TEST_MUTEX.lock().await;
    for scenario in [
        "absent",
        "existing",
        "defaults",
        "disabled",
        "invalid-cert",
        "invalid-tls",
        "secret-name",
        "secret-namespace",
        "secret-missing-name",
        "secret-missing-namespace",
        "secret-conflict-manual",
        "secret-conflict-legacy",
        "secret-conflict-recreated",
        "secret-conflict-manager",
        "secret-conflict-issuer",
        "secret-conflict-type",
        "secret-conflict-uid",
        "secret-conflict-version",
        "create-race",
        "tls-name",
        "tls-namespace",
        "tls-missing-name",
        "tls-missing-namespace",
    ] {
        let capture = NotificationCapture::install();
        let mut acme = test_acme();
        acme.metadata.name = Some("issuer".into());
        acme.metadata.namespace = (scenario != "defaults").then(|| "source-ns".into());
        acme.metadata.resource_version = Some("source-rv".into());
        acme.spec.private_key_secret_ref.name = "account-key".into();
        acme.spec.external_account_binding = Some(
            serde_json::from_value(json!({"keyId":"kid","keySecretRef":{"name":"eab-key","namespace":"eab-ns"}}))
                .unwrap(),
        );
        acme.spec.storage.secret_name = "certificate-output".into();
        acme.spec.auto_edgion_tls.name = (scenario != "defaults").then(|| "tls-output".into());
        acme.spec.auto_edgion_tls.enabled = scenario != "disabled";
        acme.spec.auto_edgion_tls.parent_refs =
            Some(serde_json::from_value(json!([{"name":"https-edge","sectionName":"https","port":443}])).unwrap());
        if scenario == "invalid-cert" {
            acme.spec.storage.secret_name = "bad/name".into();
        }
        if matches!(scenario, "invalid-tls" | "disabled") {
            acme.spec.auto_edgion_tls.name = Some("bad/name".into());
        }
        let namespace = acme.metadata.namespace.as_deref().unwrap_or("default").to_string();
        let runtime = Arc::new(ControllerRuntime::default());
        let gateways = Arc::new(ResourceProcessor::<Gateway>::new(
            "Gateway",
            8,
            Arc::new(NoopGatewayHandler),
            runtime.clone(),
        ));
        let mut gateway = test_gateway();
        gateway.metadata.namespace = Some(namespace.clone());
        gateways.save(gateway);
        runtime.processor_registry.register(gateways);
        let mut processed = acme.clone();
        processed.spec.resolved_listener_attachments =
            Some(resolve_acme_listener_attachments(&processed, &runtime).unwrap());
        processed
            .spec
            .current_status
            .get_or_insert_with(Default::default)
            .conditions = vec![
            condition_true(
                condition_types::ACCEPTED,
                condition_reasons::ACCEPTED,
                "Accepted",
                acme.metadata.generation,
            ),
            condition_true(
                condition_types::RESOLVED_REFS,
                condition_reasons::RESOLVED_REFS,
                "Resolved",
                acme.metadata.generation,
            ),
        ];
        let owners = Arc::new(ResourceProcessor::<EdgionAcme>::new(
            "EdgionAcme",
            8,
            Arc::new(NoopAcmeHandler),
            runtime.clone(),
        ));
        // API reads carry explicit namespaces even when the immutable input defaulted it.
        processed.metadata.namespace = Some(namespace.clone());
        owners.save(processed);
        runtime.processor_registry.register(owners);
        let output_calls = Arc::new(Mutex::new(Vec::new()));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let observed = output_calls.clone();
        let recorded = writes.clone();
        let mut current = acme.clone();
        current.metadata.namespace = Some(namespace.clone());
        let client = Client::new(
            service_fn(move |request: http::Request<Body>| {
                let current = current.clone();
                let observed = observed.clone();
                let recorded = recorded.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    let path = parts.uri.path().to_string();
                    let source = path.contains("/edgionacmes/");
                    if !source {
                        observed.lock().push((parts.method.clone(), path.clone()));
                    }
                    let value = if parts.method == http::Method::GET && source {
                        serde_json::to_value(&current).unwrap()
                    } else if parts.method == http::Method::GET {
                        if matches!(scenario, "absent" | "defaults" | "disabled" | "create-race") {
                            return Ok::<_,Infallible>(Response::builder().status(404).body(Body::from(json!({"apiVersion":"v1","kind":"Status","status":"Failure","message":"missing","reason":"NotFound","code":404}).to_string().into_bytes())).unwrap());
                        }
                        let tls = path.contains("/edgiontls/");
                        let mut metadata = json!({"name":if tls {"tls-output"} else {"certificate-output"},"namespace":"source-ns","uid":if tls {"tls-uid"} else {"secret-uid"},"resourceVersion":if tls {"tls-rv"} else {"secret-rv"}});
                        if !tls && scenario != "secret-conflict-manual" {
                            metadata["labels"] =
                                json!({"edgion.io/managed-by":"acme","edgion.io/acme-resource":"issuer"});
                            if scenario != "secret-conflict-legacy" {
                                metadata["annotations"] = json!({"edgion.io/acme-resource-uid":"uid-1"});
                            }
                            match scenario {
                                "secret-conflict-recreated" => {
                                    metadata["annotations"]["edgion.io/acme-resource-uid"] = json!("old-uid")
                                }
                                "secret-conflict-manager" => {
                                    metadata["labels"]["edgion.io/managed-by"] = json!("other")
                                }
                                "secret-conflict-issuer" => {
                                    metadata["labels"]["edgion.io/acme-resource"] = json!("other")
                                }
                                "secret-conflict-uid" => metadata["uid"] = json!(null),
                                "secret-conflict-version" => metadata["resourceVersion"] = json!(null),
                                _ => {}
                            }
                        }
                        let prefix = if tls { "tls" } else { "secret" };
                        if scenario == format!("{prefix}-name") {
                            metadata["name"] = json!("decoy");
                        }
                        if scenario == format!("{prefix}-namespace") {
                            metadata["namespace"] = json!("decoy-ns");
                        }
                        if scenario == format!("{prefix}-missing-name") {
                            metadata.as_object_mut().unwrap().remove("name");
                        }
                        if scenario == format!("{prefix}-missing-namespace") {
                            metadata.as_object_mut().unwrap().remove("namespace");
                        }
                        if tls {
                            json!({"apiVersion":"edgion.io/v1","kind":"EdgionTls","metadata":metadata})
                        } else {
                            json!({"apiVersion":"v1","kind":"Secret","metadata":metadata,"type":if scenario == "secret-conflict-type" {"Opaque"} else {"kubernetes.io/tls"}})
                        }
                    } else {
                        if path.ends_with("/secrets") {
                            assert_eq!(parts.method, http::Method::POST);
                            if scenario == "create-race" {
                                return Ok::<_,Infallible>(Response::builder().status(409).body(Body::from(json!({"apiVersion":"v1","kind":"Status","status":"Failure","message":"exists","reason":"AlreadyExists","code":409}).to_string().into_bytes())).unwrap());
                            }
                        } else {
                            assert_eq!(parts.method, http::Method::PATCH);
                            assert_eq!(
                                parts.headers[http::header::CONTENT_TYPE],
                                "application/apply-patch+yaml"
                            );
                            let query = parts.uri.query().unwrap();
                            assert!(query.contains("fieldManager=edgion-acme-controller"));
                            assert!(query.contains("force=true"));
                        }
                        let value: serde_json::Value =
                            serde_json::from_slice(&body.collect_bytes().await.unwrap()).unwrap();
                        recorded.lock().push((path, value.clone()));
                        if source {
                            let mut response = serde_json::to_value(current).unwrap();
                            response["status"] = value["status"].clone();
                            response
                        } else {
                            value
                        }
                    };
                    Ok::<_, Infallible>(Response::new(Body::from(value.to_string().into_bytes())))
                }
            }),
            "unused-default",
        );
        let api = Api::namespaced(client.clone(), &namespace);
        let pem = test_leaf_pem(4);
        let attempt = test_attempt(client.clone(), acme, runtime, capture.generation);
        let result = publish_certificate(
            &client,
            &api,
            &attempt,
            &AcmeCertificateResult {
                certificate_pem: pem.clone(),
                private_key_pem: Zeroizing::new("private-sentinel".into()),
            },
            "account-uri",
        )
        .await;
        let successful = matches!(scenario, "absent" | "existing" | "defaults" | "disabled");
        assert_eq!(result.is_ok(), successful, "{scenario}: {result:?}");
        let secret_namespace = namespace.as_str();
        let creating = matches!(scenario, "absent" | "defaults" | "disabled" | "create-race");
        let secret_write_path = if creating {
            format!("/api/v1/namespaces/{namespace}/secrets")
        } else {
            format!("/api/v1/namespaces/{namespace}/secrets/certificate-output")
        };
        let tls_name = if scenario == "defaults" {
            "acme-issuer"
        } else {
            "tls-output"
        };
        let secret_path = format!("/api/v1/namespaces/{secret_namespace}/secrets/certificate-output");
        let tls_path = format!("/apis/edgion.io/v1/namespaces/{namespace}/edgiontls/{tls_name}");
        let mut expected_calls = Vec::new();
        if !scenario.starts_with("invalid-") {
            expected_calls.push((http::Method::GET, secret_path.clone()));
            if !scenario.starts_with("secret-") {
                expected_calls.push((
                    if creating {
                        http::Method::POST
                    } else {
                        http::Method::PATCH
                    },
                    secret_write_path.clone(),
                ));
                if scenario != "disabled" && scenario != "create-race" {
                    expected_calls.push((http::Method::GET, tls_path.clone()));
                    if !scenario.starts_with("tls-") {
                        expected_calls.push((http::Method::PATCH, tls_path));
                    }
                }
            }
        }
        assert_eq!(*output_calls.lock(), expected_calls, "{scenario}");
        if scenario == "create-race" {
            assert!(!result.unwrap_err().is::<CertificateSecretConflict>());
            assert!(writes.lock().is_empty());
            continue;
        }
        if scenario.starts_with("secret-conflict-") {
            assert!(result.unwrap_err().is::<CertificateSecretConflict>());
            assert!(writes.lock().is_empty());
            assert!(matches!(
                report_certificate_conflict(&api, &attempt, "issuer").await,
                AttemptOutcome::Failed(None)
            ));
            let writes = writes.lock();
            assert_eq!(writes.len(), 1);
            assert!(writes[0].0.ends_with("/status"));
            assert_eq!(writes[0].1["status"]["phase"], "Failed");
            assert_eq!(
                writes[0].1["status"]["lastFailureReason"],
                CertificateSecretConflict.to_string()
            );
            continue;
        }
        let writes = writes.lock();
        if scenario.starts_with("invalid-") {
            assert!(output_calls.lock().is_empty());
            assert!(writes.is_empty());
            continue;
        }
        if scenario.starts_with("secret-") {
            assert_eq!(output_calls.lock().len(), 1);
            assert!(writes.is_empty());
            continue;
        }
        if scenario.starts_with("tls-") {
            assert_eq!(writes.len(), 1);
            assert!(writes[0].0.ends_with("/secrets/certificate-output"));
            assert_eq!(output_calls.lock().len(), 3);
            continue;
        }
        assert_eq!(writes.len(), if scenario == "disabled" { 2 } else { 3 });
        assert_eq!(writes[0].0, secret_write_path);
        assert_eq!(
            writes[0].1["metadata"]["annotations"]["edgion.io/acme-resource-uid"],
            "uid-1"
        );
        let secret: Secret = serde_json::from_value(writes[0].1.clone()).unwrap();
        assert_eq!(secret.metadata.name.as_deref(), Some("certificate-output"));
        assert_eq!(secret.metadata.namespace.as_deref(), Some(secret_namespace));
        assert_eq!(secret.type_.as_deref(), Some("kubernetes.io/tls"));
        assert_eq!(
            secret.data.unwrap(),
            BTreeMap::from([
                ("tls.crt".into(), ByteString(pem.into_bytes())),
                ("tls.key".into(), ByteString(b"private-sentinel".to_vec()))
            ])
        );
        assert_eq!(
            secret.metadata.labels.unwrap(),
            BTreeMap::from([
                ("edgion.io/managed-by".into(), "acme".into()),
                ("edgion.io/acme-resource".into(), "issuer".into())
            ])
        );
        if scenario == "existing" {
            assert_eq!(secret.metadata.uid.as_deref(), Some("secret-uid"));
            assert_eq!(secret.metadata.resource_version.as_deref(), Some("secret-rv"));
        }
        if scenario != "disabled" {
            assert_eq!(
                writes[1].0,
                format!("/apis/edgion.io/v1/namespaces/{namespace}/edgiontls/{tls_name}")
            );
            let tls = &writes[1].1;
            assert_eq!(tls["metadata"]["name"], tls_name);
            assert_eq!(tls["metadata"]["namespace"], namespace);
            assert_eq!(tls["metadata"]["labels"]["edgion.io/acme-resource"], "issuer");
            assert_eq!(
                tls["spec"]["secretRef"],
                json!({"name":"certificate-output","namespace":secret_namespace})
            );
            assert_eq!(tls["spec"]["hosts"], json!(["example.com"]));
            assert_eq!(
                tls["spec"]["parentRefs"],
                json!([{"name":"https-edge","sectionName":"https","port":443}])
            );
            if scenario == "existing" {
                assert_eq!(tls["metadata"]["uid"], "tls-uid");
                assert_eq!(tls["metadata"]["resourceVersion"], "tls-rv");
            }
        }
        let status = &writes.last().unwrap().1["status"];
        assert_eq!(
            writes.last().unwrap().0,
            format!("/apis/edgion.io/v1/namespaces/{namespace}/edgionacmes/issuer/status")
        );
        assert_eq!(status["phase"], "Ready");
        assert_eq!(status["secretName"], "certificate-output");
        if scenario == "disabled" {
            assert!(status.get("edgionTlsName").is_none());
        } else {
            assert_eq!(status["edgionTlsName"], tls_name);
        }
    }
}
