use super::*;
use crate::plugins::runtime::edgion_config_data::{get_global_edgion_config_data_store, EdgionConfigDataStore};
use edgion_common::conf_sync::traits::ConfHandler;
use edgion_resources::{refs::plugin_fields::PreparedPluginReferences, EdgionPlugin, EdgionPlugins};
use serde_json::json;
use std::collections::{HashMap, HashSet};

fn artifact(name: &str) -> EdgionConfigData {
    serde_json::from_value(json!({"metadata":{"name":name,"namespace":"wasm-tests","uid":"uid-1"},
        "spec":{"data":{"type":"WasmArtifact","config":{"source":{"url":"http://example.invalid/guest"},"sha256":"a".repeat(64)}}}
    }))
    .unwrap()
}

#[test]
fn wasm_artifact_secret_url_rotation_and_withdrawal() {
    let make = |url: Option<&str>| -> EdgionConfigData {
        serde_json::from_value(json!({"metadata":{"name":"private","namespace":"apps","uid":"one"},
        "spec":{"data":{"type":"WasmArtifact","config":{"source":{"urlSecretRef":{"name":"signed","key":"url"},
            "resolvedUrl":url},"sha256":"a".repeat(64)}}}}))
        .unwrap()
    };
    let first = make(Some("https://host/module?signature=1"));
    let slot = Slot::reconcile(&first, None).unwrap();
    assert!(Arc::ptr_eq(&slot, &Slot::reconcile(&first, Some(&slot)).unwrap()));
    let mut public = first.clone();
    let ConfigEntry::WasmArtifact(a) = &mut public.spec.data else {
        panic!()
    };
    a.source.url = a.source.resolved_url.take();
    a.source.url_secret_ref = None;
    let public_slot = Slot::reconcile(&public, Some(&slot)).unwrap();
    assert!(!Arc::ptr_eq(&slot, &public_slot));
    assert!(!Arc::ptr_eq(
        &public_slot,
        &Slot::reconcile(&first, Some(&public_slot)).unwrap()
    ));
    let next = make(Some("https://host/module?signature=2"));
    assert!(!Arc::ptr_eq(&slot, &Slot::reconcile(&next, Some(&slot)).unwrap()));
    slot.compiled.store(Some(compiled_guest()));
    *slot.state.lock() = State::Ready;
    assert!(Arc::ptr_eq(&slot, &Slot::reconcile(&next, Some(&slot)).unwrap()));
    let changed = make(Some("https://host/other?signature=2"));
    let new = Slot::reconcile(&changed, Some(&slot)).unwrap();
    assert!(new.compiled.load().is_none());
    for url in [
        None,
        Some("http://host/module"),
        Some("https://user@host/module"),
        Some("https://host/module#fragment"),
    ] {
        assert!(Slot::reconcile(&make(url), Some(&slot)).is_none());
    }
}

#[test]
fn relist_visibility_add_replacement_and_withdrawal() {
    let store = EdgionConfigDataStore::new();
    let mut raw = artifact("a");
    let key = "wasm-tests/a";
    let map = |raw: &EdgionConfigData| HashMap::from([(key.to_string(), Arc::new(raw.clone()))]);
    let live = || store.capture_snapshot().artifact(key).cloned();
    store.full_set(&map(&raw));
    let first = live().unwrap();
    raw.spec.visibility = ConfigDataVisibility::Cluster;
    store.full_set(&map(&raw));
    assert!(Arc::ptr_eq(&first, &live().unwrap()));
    store.partial_update(map(&raw), HashMap::new(), HashSet::new());
    let second = live().unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    raw.metadata.uid = Some("uid-2".into());
    store.partial_update(HashMap::new(), map(&raw), HashSet::new());
    assert!(!Arc::ptr_eq(&second, &live().unwrap()));
    raw.spec.enable = false;
    store.partial_update(HashMap::new(), map(&raw), HashSet::new());
    assert!(live().is_none());
    raw.spec.enable = true;
    store.full_set(&map(&raw));
    assert!(live().is_some());
    let mut submitted = serde_json::to_value(&raw).unwrap();
    submitted["spec"]["active"] = serde_json::json!("invalid");
    let raw = serde_json::from_value(submitted).unwrap();
    store.partial_update(HashMap::new(), map(&raw), HashSet::new());
    assert!(live().is_none());
}

fn deployment(names: &[&str], owner: &str) -> Arc<Deployment> {
    deployment_in(names, owner, Some("wasm-tests"))
}

fn deployment_in(names: &[&str], owner: &str, namespace: Option<&str>) -> Arc<Deployment> {
    let refs: Vec<_> = names.iter().map(|name| json!({"name":name})).collect();
    let plugin:EdgionPlugins=serde_json::from_value(json!({"metadata":{"namespace":namespace,"name":owner},
        "spec":{"requestPlugins":[{"type":"Wasm","config":{"artifactRefs":refs,"requestHooks":false,"response":{"headers":true}}}]}
    })).unwrap();
    let prepared = PreparedPluginReferences::from_plugins(&plugin);
    let bound = prepared.bind(&plugin).unwrap();
    let entry = bound.request_entries().next().unwrap();
    let EdgionPlugin::Wasm(config) = entry.config() else {
        panic!()
    };
    Deployment::new(&entry, config, CalloutGrant::none()).unwrap()
}

fn compiled_guest() -> Arc<Compiled> {
    let bytes = wat::parse_str(
        r#"(module (memory (export "memory") 1)
        (func (export "proxy_on_memory_allocate") (param i32) (result i32) i32.const 1024)
        (func (export "proxy_on_context_create") (param i32 i32))
        (func (export "proxy_on_vm_start") (param i32 i32) (result i32) i32.const 1)
        (func (export "proxy_on_configure") (param i32 i32) (result i32) i32.const 1)
        (func (export "proxy_on_response_headers") (param i32 i32 i32) (result i32) i32.const 0))"#,
    )
    .unwrap();
    let (module, report, _) = compile_bytes(global_vm_manager().engine().unwrap(), &bytes, None).unwrap();
    Arc::new(Compiled {
        module,
        report,
        label: "url:test".into(),
        manifest_digest: None,
        _permit: admission::artifact_permits().try_acquire_owned().unwrap(),
    })
}

#[tokio::test]
async fn ordered_guest_reuse_isolation_and_delayed_acquire_after_retirement() {
    let store = get_global_edgion_config_data_store();
    let key = "wasm-tests/pinned";
    store.insert_raw_for_test(key, Arc::new(artifact("pinned")));
    let slot = snapshot().artifact(key).unwrap().clone();
    let compiled = compiled_guest();
    let alive = Arc::downgrade(&compiled);
    slot.compiled.store(Some(compiled));
    let a = deployment(&["pinned"], "consumer");
    let b = deployment(&["pinned"], "other");
    *slot.state.lock() = State::Ready;
    let cold = a.observation("default", &snapshot());
    assert_eq!(cold.references[0].state, State::Preparing);
    assert!(cold.selected.is_none());
    let initial = [a.clone(), b.clone()];
    publish(&[], &initial, &HashSet::new(), || {});
    tokio::time::timeout(Duration::from_secs(8), async {
        while a.select().is_none() || b.select().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    let pin = a.select().unwrap();
    a.update();
    assert!(pin.selected_for_tick());
    assert_eq!(a.observation("default", &snapshot()).selected.as_deref(), Some(key));
    assert!(!Arc::ptr_eq(&pin, &b.select().unwrap()));
    let next = deployment(&["missing", "pinned"], "consumer");
    publish(&initial, std::slice::from_ref(&next), &HashSet::new(), || {
        assert!(!pin.retired.load(Ordering::Acquire));
        assert!(!pin.selected_for_tick());
        assert!(Arc::ptr_eq(&pin, &next.select().unwrap()));
    });
    assert!(a.select().is_none());
    next.update();
    assert!(pin.selected_for_tick());
    // Policy masking can keep the same compiled wrapper in the entry
    // cache even though the prior executable demand went away.
    let both = [next.clone(), b.clone()];
    publish(std::slice::from_ref(&next), &both, &HashSet::new(), || {});
    tokio::time::timeout(Duration::from_secs(5), async {
        while b.select().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .unwrap();
    publish(&both, std::slice::from_ref(&next), &HashSet::new(), || {});
    store.partial_update(HashMap::new(), HashMap::new(), HashSet::from([key.to_owned()]));
    assert!(next.select().is_none());
    assert!(!pin.selected_for_tick());
    publish(&[next], &[], &HashSet::new(), || {});
    drop(slot);
    assert!(pin.retired.load(Ordering::Acquire));
    let mut lease = pin.acquire(1000).unwrap();
    lease.open_response_context().unwrap();
    drop(lease);
    assert_eq!(pin.pool_len(), 0);
    assert!(!pin.tick_enabled.load(Ordering::Acquire));
    assert!(alive.upgrade().is_some());
    drop(pin);
    tokio::time::timeout(Duration::from_secs(3), async {
        while alive.upgrade().is_some() {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
}

#[test]
fn tls_inheritance_follows_the_effective_client_selection() {
    use edgion_resources::plugin_configs::WasmFetchSpec;
    let defaults = |verify: bool| {
        Arc::new(GlobalOutboundTlsSnapshot::from_configs([Arc::new(
            serde_json::from_value(json!({
                "metadata":{"name":"test-defaults"},"spec":{"outboundTls":{"verify":verify}}
            }))
            .unwrap(),
        )]))
    };
    let raw = artifact("inherited");
    for (tls, reuse) in [
        (None, true),
        (Some(json!({"enabled":false})), true),
        (Some(json!({"enabled":true})), false),
        (Some(json!({"enabled":true,"verify":true})), true),
    ] {
        let mut raw = raw.clone();
        let ConfigEntry::WasmArtifact(a) = &mut raw.spec.data else {
            panic!()
        };
        a.source.url = Some("https://example.invalid/guest".into());
        a.source.fetch = Some(WasmFetchSpec {
            timeout_ms: 1000,
            tls: tls.map(|v| serde_json::from_value(v).unwrap()),
            ..Default::default()
        });
        let ConfigEntry::WasmArtifact(a) = &raw.spec.data else {
            panic!()
        };
        let first = Slot::with_defaults(&raw, a, None, defaults(true)).unwrap();
        let second = Slot::with_defaults(&raw, a, Some(&first), defaults(false)).unwrap();
        assert_eq!(Arc::ptr_eq(&first, &second), reuse);
    }
}

#[test]
fn foreign_scope_requires_exact_owner_slot_and_order() {
    use edgion_resources::plugin_configs::wasm::ArtifactProof;
    let mut plugin:EdgionPlugins=serde_json::from_value(json!({"metadata":{"namespace":"apps","name":"auth","uid":"first"},
        "spec":{"requestPlugins":[{"type":"Wasm","config":{"artifactRefs":[{"namespace":"repo","name":"a"},{"name":"local"}]}}]}
    })).unwrap();
    let read = |plugin: &EdgionPlugins| {
        let prepared = PreparedPluginReferences::from_plugins(plugin);
        let bound = prepared.bind(plugin).unwrap();
        let entry = bound.request_entries().next().unwrap();
        let EdgionPlugin::Wasm(config) = entry.config() else {
            panic!()
        };
        let (owner, index) = entry.artifact_owner().unwrap();
        let deployment = Deployment::new(&entry, config, CalloutGrant::none()).unwrap();
        assert_eq!(deployment.candidates[1].scope, IpReadScope::SameNamespace);
        (
            deployment.candidates[0].scope,
            ArtifactProof {
                owner,
                index,
                keys: config.artifact_keys("apps").unwrap(),
                scopes: vec![IpReadScope::GrantAuthorized, IpReadScope::SameNamespace],
            },
        )
    };
    let (scope, proof) = read(&plugin);
    assert_eq!(scope, IpReadScope::Denied);
    for change in 0..4 {
        let mut injected = proof.clone();
        match change {
            0 => injected.owner.uid = Some("second".into()),
            1 => injected.index = 1,
            2 => injected.keys.reverse(),
            _ => {}
        }
        let EdgionPlugin::Wasm(config) = &mut plugin.spec.request_plugins.as_mut().unwrap()[0].plugin else {
            panic!()
        };
        config.artifact_proof = Some(injected);
        assert_eq!(
            read(&plugin).0,
            if change == 3 {
                IpReadScope::GrantAuthorized
            } else {
                IpReadScope::Denied
            }
        );
    }
}

#[tokio::test]
async fn withdrawing_slot_cancels_pending_preparation() {
    let store = EdgionConfigDataStore::new();
    let key = "wasm-tests/cancel";
    store.insert_raw_for_test(key, Arc::new(artifact("cancel")));
    let slot = store.capture_snapshot().artifact(key).unwrap().clone();
    let (started, running) = tokio::sync::oneshot::channel();
    let (keep_alive, dropped) = tokio::sync::oneshot::channel::<()>();
    assert!(slot.task.handle().spawn(0, async move {
        let _guard = keep_alive;
        started.send(()).unwrap();
        std::future::pending::<()>().await;
    }));
    running.await.unwrap();
    store.partial_update(HashMap::new(), HashMap::new(), HashSet::from([key.to_owned()]));
    assert!(tokio::time::timeout(Duration::from_secs(2), dropped)
        .await
        .unwrap()
        .is_err());
    assert!(slot.compiled.load().is_none());
}

#[test]
fn withdrawn_artifact_releases_capacity_despite_old_config_snapshot() {
    let store = EdgionConfigDataStore::new();
    let key = "wasm-tests/withdrawn";
    store.insert_raw_for_test(key, Arc::new(artifact("withdrawn")));
    let old = store.capture_snapshot();
    let slot = old.artifact(key).unwrap();
    let compiled = compiled_guest();
    let alive = Arc::downgrade(&compiled);
    slot.compiled.store(Some(compiled));
    *slot.state.lock() = State::Ready;

    store.partial_update(HashMap::new(), HashMap::new(), HashSet::from([key.to_owned()]));
    assert!(old.get_raw_by_key(key).is_some());
    assert!(alive.upgrade().is_none());
}

#[test]
fn bad_digest_precedes_module_analysis() {
    let result = compile_bytes(global_vm_manager().engine().unwrap(), b"bad", Some("a".repeat(64)));
    assert!(matches!(result, Err(error) if error.starts_with("sha256 mismatch")));
}

#[test]
fn artifact_admission_bounds_and_closing_visibility() {
    assert_eq!(admission::WasmLimits::default().max_artifacts, 32);
    for n in [0, 1, 256, 257] {
        let limits = admission::WasmLimits {
            max_artifacts: n,
            ..Default::default()
        };
        assert_eq!(limits.validate().is_ok(), (1..=256).contains(&n));
    }
    let store = EdgionConfigDataStore::new();
    let mut raw = artifact("restricted");
    let key = "wasm-tests/restricted";
    let c = Candidate {
        key: key.to_owned(),
        scope: IpReadScope::ClusterOnly,
        guest: ArcSwapOption::empty(),
    };
    raw.spec.visibility = ConfigDataVisibility::Cluster;
    store.insert_raw_for_test(key, Arc::new(raw.clone()));
    let before = store.capture_snapshot();
    let slot = c.authorized(&before).unwrap();
    raw.spec.visibility = ConfigDataVisibility::Namespace;
    store.insert_raw_for_test(key, Arc::new(raw));
    let after = store.capture_snapshot();
    assert!(Arc::ptr_eq(slot, after.artifact(key).unwrap()));
    assert!(matches!(c.authorized(&after), Err(State::Forbidden)));
}

#[test]
fn raw_owner_identity_distinguishes_bare_and_qualified_default() {
    let bare = deployment_in(&["module"], "consumer", None);
    let named = deployment_in(&["module"], "consumer", Some("default"));
    assert_eq!(bare.owner_key, "consumer");
    assert_eq!(named.owner_key, "default/consumer");
    assert_eq!(bare.candidates[0].key, named.candidates[0].key);
    assert_ne!(bare.identity, named.identity);
    assert_eq!(bare.identity, deployment_in(&["module"], "consumer", None).identity);
}

#[tokio::test]
async fn capacity_recovers_after_another_store_releases_guest_bytes() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::vm_manager::artifacts::tests",
        "capacity_recovers_after_another_store_releases_guest_bytes",
        "EDGION_ARTIFACT_BUDGET_CHILD",
        "bounded",
        || async {
            admission::initialize(admission::WasmLimits {
                guest_memory_bytes: 65536,
                max_idle_guest_memory_bytes: 0,
                ..Default::default()
            })
            .unwrap();
            let competing = admission::GuestMemory::default();
            assert!(competing.reserve(65536));
            let key = "wasm-tests/recover";
            get_global_edgion_config_data_store().insert_raw_for_test(key, Arc::new(artifact("recover")));
            let slot = snapshot().artifact(key).unwrap().clone();
            slot.compiled.store(Some(compiled_guest()));
            *slot.state.lock() = State::Ready;
            let d = deployment(&["recover"], "consumer");
            tokio::time::pause();
            publish(&[], std::slice::from_ref(&d), &HashSet::new(), || {});
            let start = std::time::Instant::now();
            while d.observation("test", &snapshot()).references[0].state != State::Capacity {
                assert!(start.elapsed() < Duration::from_secs(10));
                tokio::task::yield_now().await;
            }
            assert!(d.select().is_none());
            drop(competing);
            tokio::time::advance(Duration::from_secs(LOAD_RETRY_SECS + 1)).await;
            while d.select().is_none() {
                assert!(start.elapsed() < Duration::from_secs(15));
                tokio::task::yield_now().await;
            }
            publish(&[d], &[], &HashSet::new(), || {});
        },
    )
    .await;
}

// Exercise the production compiler and guest setup directly in ABI/lease tests.
// Guest tests run in isolated subprocesses. Seed the matching ConfigData
// generation without starting a second background compiler or a watcher.
pub(in crate::plugins::http::wasm) fn initialize_fixture(
    runtime: &Arc<Deployment>,
    manager: &WasmVmManager,
    bytes: &[u8],
    linker: impl FnOnce(&mut Linker<HostState>) -> Result<(), String>,
) -> Result<Arc<ModuleEntry>, String> {
    let (module, report, _) = compile_bytes(manager.engine()?, bytes, None)?;
    let compiled = Arc::new(Compiled {
        module,
        report,
        manifest_digest: None,
        label: "artifact:guest".to_string(),
        _permit: admission::artifact_permits().try_acquire_owned().unwrap(),
    });
    let target = Arc::downgrade(&compiled);
    let prepared = initialize_guest(
        compiled,
        runtime.config(),
        Arc::new(TickCalloutState::new(runtime.grant.clone())),
        linker,
    )
    .map_err(|error| error.to_string())?;
    let entry = prepared.entry;
    *entry.tick_owner.lock() = Arc::downgrade(runtime);
    // Populate the last choice so a fixture may prepend unavailable references.
    let candidate = runtime.candidates.last().unwrap();
    if snapshot().artifact(&candidate.key).is_none() {
        use base64::Engine as _;
        let (namespace, name) = candidate.key.split_once('/').unwrap();
        let raw = serde_json::from_value(json!({
            "metadata":{"namespace":namespace,"name":name,"uid":name},
            "spec":{"data":{"type":"WasmArtifact","config":{
                "source":{"inline":base64::engine::general_purpose::STANDARD.encode(bytes)}
            }}}
        }))
        .unwrap();
        get_global_edgion_config_data_store().insert_raw_for_test(&candidate.key, Arc::new(raw));
    }
    let generation = candidate.authorized(&snapshot()).unwrap().generation.clone();
    candidate.guest.store(Some(Arc::new(Guest {
        abandoned: AtomicBool::new(false),
        handed_off: AtomicBool::new(false),
        generation,
        target,
        task: PluginTaskOwner::new(),
        ready: ArcSwapOption::from(Some(entry.clone())),
        state: Mutex::new(State::Ready),
    })));
    runtime.active.store(true, Ordering::Release);
    entry.activate_tick(prepared.tick_period_ms);
    Ok(entry)
}

#[test]
fn rotating_bound_credentials_preserves_ready_code_but_revocation_withdraws_it() {
    let http = |header: Option<&str>| -> EdgionConfigData {
        serde_json::from_value(json!({
            "metadata":{"name":"auth","namespace":"apps","uid":"one"},
            "spec":{"data":{"type":"WasmArtifact","config":{
                "sha256":"a".repeat(64),
                "source":{"url":"https://example.invalid/module","fetch":{
                    "authHeaderSecretRef":{"name":"repo","key":"authorization"},
                    "resolvedAuthHeader":header
                }}
            }}}
        }))
        .unwrap()
    };
    let first = Slot::reconcile(&http(Some("Bearer first")), None).unwrap();
    let rotated = http(Some("Bearer next"));
    let next = Slot::reconcile(&rotated, Some(&first)).unwrap();
    assert!(!Arc::ptr_eq(&next, &first), "pending retry must get fresh credentials");
    first.compiled.store(Some(compiled_guest()));
    *first.state.lock() = State::Ready;
    assert!(Arc::ptr_eq(&Slot::reconcile(&rotated, Some(&first)).unwrap(), &first));
    for value in [None, Some(""), Some("invalid\r\nvalue")] {
        assert!(Slot::reconcile(&http(value), Some(&first)).is_none());
    }

    let oci = |secret: &str, auth: Option<&str>| -> EdgionConfigData {
        serde_json::from_value(json!({
            "metadata":{"name":"oci","namespace":"apps","uid":"one"},
            "spec":{"data":{"type":"WasmArtifact","config":{"source":{"oci":{
                "image":"private.test/team/guest:latest","pullSecretRef":{"name":secret},
                "resolvedPullSecret":auth.map(|a|json!({"auths":{"private.test":{"auth":a}}}).to_string())
            }}}}}
        }))
        .unwrap()
    };
    let original = Slot::reconcile(&oci("one", Some("dTpw")), None).unwrap();
    let code = compiled_guest();
    original.compiled.store(Some(code.clone()));
    *original.state.lock() = State::Ready;
    let outgoing = original.task.handle();
    let next = Slot::reconcile(&oci("one", Some("dTpx")), Some(&original)).unwrap();
    // The snapshot swap and old.cancel() have not happened yet. The old
    // worker must already be unable to publish a tag newer than our copy.
    assert!(outgoing
        .with_active(|| original.compiled.store(Some(compiled_guest())))
        .is_none());
    assert!(Arc::ptr_eq(&code, &original.compiled.load_full().unwrap()));
    assert!(!Arc::ptr_eq(&original, &next), "poller must get the new credential");
    assert!(Arc::ptr_eq(&original.generation, &next.generation));
    assert!(Arc::ptr_eq(&code, &next.compiled.load_full().unwrap()));
    assert!(Slot::reconcile(&oci("one", None), Some(&original)).is_none());
    let changed = Slot::reconcile(&oci("two", Some("dTpx")), Some(&original)).unwrap();
    assert!(!Arc::ptr_eq(&original.generation, &changed.generation));
    assert!(changed.compiled.load().is_none());
}

async fn wait_until(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("artifact or guest did not reach expected state");
}

#[tokio::test]
async fn oci_tag_refresh_replaces_guest_and_tick_while_pinned_requests_survive() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::vm_manager::artifacts::tests",
        "oci_tag_refresh_replaces_guest_and_tick_while_pinned_requests_survive",
        "EDGION_WASM_TAG_CHILD",
        "refresh",
        || async {
            exercise_oci_refresh().await;
        },
    )
    .await;
}

async fn advance_oci_poll(slot: &Slot) {
    wait_until(|| slot.generation.next_poll.lock().is_some()).await;
    let prior = slot.generation.next_poll.lock().expect("scheduled OCI poll");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(OCI_ALWAYS_RECHECK_SECS + 1)).await;
    tokio::time::resume();
    // The old deadline can remain visible throughout manifest resolution.
    wait_until(|| slot.generation.next_poll.lock().is_some_and(|next| next > prior)).await;
}

async fn exercise_oci_refresh() {
    use edgion_common::observe::{
        cardinality_guard::CardinalityMode,
        metrics_api::{install_global_recorder, render_metrics, RecorderConfig},
    };
    install_global_recorder(RecorderConfig {
        service: "edgion-gateway",
        idle_timeout_secs: 60,
        histogram_buckets: &[],
        cardinality_cap: 10000,
        cardinality_mode: CardinalityMode::Enforce,
    })
    .unwrap();
    async fn assert_failures(expected: u64) {
        let bytes = axum::body::to_bytes(render_metrics().into_body(), 1 << 20)
            .await
            .unwrap();
        let lines: Vec<_> = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("edgion_gateway_wasm_refresh_failures_total"))
            .collect();
        assert_eq!(
            lines,
            [format!(
                "edgion_gateway_wasm_refresh_failures_total{{service=\"edgion-gateway\"}} {expected}"
            )]
        );
    }
    use super::super::tests::TICK_GUEST;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    async fn mount(server: &MockServer, bytes: &[u8]) {
        let digest = format!("sha256:{}", hex::encode(Sha256::digest(bytes)));
        let manifest = json!({
            "schemaVersion":2,
            "mediaType":"application/vnd.oci.image.manifest.v1+json",
            "layers":[{"mediaType":"application/vnd.module.wasm.content.layer.v1+wasm","digest":digest,"size":bytes.len()}]
        });
        Mock::given(method("GET"))
            .and(path("/v2/test/wasm/manifests/latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v2/test/wasm/blobs/{digest}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec()))
            .mount(server)
            .await;
    }
    let server = MockServer::start().await;
    let host = server.uri().trim_start_matches("http://").to_owned();
    let mut raw: EdgionConfigData = serde_json::from_value(json!({
        "metadata":{"name":"tag","namespace":"wasm-tests","uid":"one"},
        "spec":{"data":{"type":"WasmArtifact","config":{"source":{"oci":{"image":format!("{host}/test/wasm:latest")}}}}}
    }))
    .unwrap();
    oci::cache::configure_oci_memory_cache(oci::cache::OciMemoryCacheConfig {
        max_bytes: 1024 * 1024,
        max_entries: 32,
        ttl: Duration::from_secs(3600),
        purge_interval: Duration::from_secs(300),
    })
    .unwrap();
    let key = "wasm-tests/tag";
    let store = get_global_edgion_config_data_store();
    let apply = |raw: &EdgionConfigData| store.full_set(&HashMap::from([(key.to_owned(), Arc::new(raw.clone()))]));
    let mut bytes = wat::parse_str(TICK_GUEST).unwrap();
    mount(&server, b"bad initial module").await;
    apply(&raw);
    let slot = snapshot().artifact(key).unwrap().clone();
    wait_until(|| *slot.state.lock() == State::CompileFailed).await;
    assert_failures(0).await;
    advance_oci_poll(&slot).await;
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        3,
        "unchanged invalid tag only needs a manifest probe"
    );
    server.reset().await;
    mount(&server, &bytes).await;
    advance_oci_poll(&slot).await;
    assert_failures(0).await;
    // The artifact owner polls even without a single deployment.
    server.reset().await;
    advance_oci_poll(&slot).await;
    assert!(slot.refresh_failed());
    assert_eq!(slot.refresh_failures(), 1);
    assert_eq!(*slot.state.lock(), State::Ready);
    assert_failures(1).await;
    mount(&server, &bytes).await;
    advance_oci_poll(&slot).await;
    assert!(!slot.refresh_failed());
    assert_failures(1).await;
    server.reset().await;
    let d = deployment(&["tag"], "consumer");
    publish(&[], std::slice::from_ref(&d), &HashSet::new(), || {});
    wait_until(|| d.select().is_some_and(|e| e.tick_task.lock().is_some())).await;
    let first = d.select().unwrap();
    let mut pinned = first.acquire(500).unwrap();
    let pending =
        crate::plugins::http::wasm::request::WasmRequestBinding::pending_with(Arc::new(()), d.select_for_request());
    for _ in 0..100 {
        assert!(Arc::ptr_eq(&first, &d.select().unwrap()));
    }
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        0,
        "no request-time registry access"
    );

    // A warm manifest and layer prove OCI integrity, not the requested
    // final Wasm checksum. Neither digest-pinned read may hit the registry.
    let manifest = first._artifact.manifest_digest.as_ref().unwrap();
    let pinned_image = |sum: String| -> EdgionConfigData {
        serde_json::from_value(json!({
            "metadata":{"name":"pinned","namespace":"wasm-tests","uid":"pin"},
            "spec":{"data":{"type":"WasmArtifact","config":{"sha256":sum,
                "source":{"oci":{"image":format!("{host}/test/wasm@{manifest}")}}}}}
        }))
        .unwrap()
    };
    let matching = pinned_image(hex::encode(Sha256::digest(&bytes)));
    assert!(prepare(&matching, None, "oci").await.is_ok());
    let mismatched = pinned_image("0".repeat(64));
    assert!(matches!(
        prepare(&mismatched, None, "oci").await,
        Err((State::DigestMismatch, Retry::OnManifestChange(_)))
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 0);

    // Invalid replacement must leave the old guest selected. Wait for
    // the failed compilation to return the candidate permit.
    let others: Vec<_> = (0..8).map(|i| deployment(&["tag"], &format!("other-{i}"))).collect();
    publish(&[], &others, &HashSet::new(), || {});
    wait_until(|| others.iter().all(|consumer| consumer.select().is_some())).await;
    server.reset().await;
    mount(&server, b"not a module").await;
    advance_oci_poll(&slot).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    wait_until(|| admission::artifact_permits().available_permits() + 1 == admission::limits().max_artifacts).await;

    assert!(Arc::ptr_eq(&first, &d.select().unwrap()));
    assert_eq!(*slot.state.lock(), State::Ready);
    assert!(slot.refresh_failed());
    assert_failures(2).await;
    assert_eq!(d.decision(&d.select_for_request().unwrap()), Some(("retained", key)));
    assert_eq!(d.decision(pending.pending_selection().unwrap()), None);
    for consumer in &others {
        assert!(consumer.select().is_some());
    }
    publish(&others, &[], &HashSet::new(), || {});
    advance_oci_poll(&slot).await;
    assert!(slot.refresh_failed());
    server.reset().await;
    mount(&server, &bytes).await;
    advance_oci_poll(&slot).await;
    assert!(!slot.refresh_failed());
    server.reset().await;
    mount(&server, b"not a module").await;
    advance_oci_poll(&slot).await;
    assert!(slot.refresh_failed());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_failures(2).await;

    // A valid module can still fail at guest initialization. Keep A serving
    // while B retries. A later healthy C must supersede that retry.
    server.reset().await;
    let rejected_guest = wat::parse_str(
        r#"(module
        (memory (export "memory") 1)
        (func (export "proxy_on_vm_start") (param i32 i32) (result i32) (i32.const 0))
        (func (export "proxy_on_response_headers") (param i32 i32 i32) (result i32) (i32.const 0)))"#,
    )
    .unwrap();
    mount(&server, &rejected_guest).await;
    advance_oci_poll(&slot).await;
    wait_until(|| {
        d.candidates[0]
            .guest
            .load()
            .as_ref()
            .is_some_and(|g| *g.state.lock() == State::GuestInitFailed)
    })
    .await;
    let failed = Arc::downgrade(&slot.compiled.load_full().unwrap());
    assert!(!slot.refresh_failed());
    assert_failures(2).await;
    assert_ne!(failed.as_ptr(), Arc::as_ptr(&first._artifact));
    assert!(Arc::ptr_eq(&first, &d.select().unwrap()));
    assert!(first.selected_for_tick());
    assert_eq!(d.observation("test", &snapshot()).references[0].state, State::Ready);
    let retained = d.select_for_request().unwrap();
    assert_eq!(d.decision(&retained), Some(("retained", key)));

    server.reset().await;
    bytes.extend_from_slice(&[0, 1, 0]); // Empty custom section changes only the digest.
    mount(&server, &bytes).await;
    assert!(Arc::ptr_eq(&first, &d.select().unwrap()));
    advance_oci_poll(&slot).await;
    wait_until(|| {
        d.select()
            .is_some_and(|e| !Arc::ptr_eq(&first, &e) && e.tick_task.lock().is_some())
    })
    .await;
    wait_until(|| first.tick_task.lock().is_none() && failed.upgrade().is_none()).await;
    assert!(!first.tick_enabled.load(Ordering::Acquire));
    pinned
        .state_mut()
        .begin_phase(WasmPhase::RequestHeaders, vec![], vec![], HashMap::new());
    assert_eq!(pinned.call_on_request_headers(0).unwrap(), 0);
    let second = d.select().unwrap();
    assert_eq!(d.decision(&retained), Some(("retained", key)));
    assert_eq!(d.decision(&d.select_for_request().unwrap()), None);
    drop(retained);
    let loan = pending
        .take_for_response(500, |selected| assert_eq!(d.decision(selected), None))
        .unwrap()
        .expect("retired guest is still pinned by response-only request");
    assert_eq!(second.pool_len(), 1, "response must not borrow the replacement");
    loan.complete();
    assert!(pending.finish());
    assert_eq!(slot.refresh_failures(), 2);
    assert_failures(2).await;
    raw.spec.enable = false;
    apply(&raw);
    assert!(d.select().is_none());
    assert!(!second.selected_for_tick());
    assert!(slot.compiled.load().is_none());
    assert!(snapshot().artifact(key).is_none());
    assert!(slot
        .task
        .handle()
        .with_active(|| slot.record_refresh_failure())
        .is_none());
    assert_failures(2).await;
    wait_until(|| second.tick_task.lock().is_none()).await;
    publish(&[d], &[], &HashSet::new(), || {});
    raw.spec.enable = true;
    for i in 0..8 {
        raw.metadata.uid = Some(format!("new-{i}"));
        apply(&raw);
        let current = snapshot().artifact(key).unwrap().clone();
        assert_eq!(current.refresh_failures(), 0);
        assert!(!current.refresh_failed());
    }
    store.full_set(&HashMap::new());
    assert!(snapshot().artifact(key).is_none());
    assert_failures(2).await;
}

#[tokio::test]
async fn artifact_permit_precedes_fetch_and_inline_digest_precedes_publication() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::vm_manager::artifacts::tests",
        "artifact_permit_precedes_fetch_and_inline_digest_precedes_publication",
        "EDGION_ARTIFACT_LIMIT_CHILD",
        "capacity",
        || async {
            let server = wiremock::MockServer::start().await;
            let mut raw = artifact("capacity");
            let ConfigEntry::WasmArtifact(a) = &mut raw.spec.data else {
                panic!()
            };
            a.source.url = Some(format!("{}/guest", server.uri()));
            let permits = admission::artifact_permits();
            let held = permits
                .clone()
                .try_acquire_many_owned(permits.available_permits() as u32)
                .unwrap();
            let result = prepare(&raw, Some(&outbound_global_default()), "url").await;
            assert!(matches!(result, Err((State::Capacity, Retry::AfterDelay))));
            assert!(server.received_requests().await.unwrap().is_empty());
            drop(held);
            let ConfigEntry::WasmArtifact(a) = &mut raw.spec.data else {
                panic!()
            };
            a.source.url = None;
            a.source.inline = Some("AGFzbQEAAAA=".into());
            assert!(matches!(
                prepare(&raw, None, "inline").await,
                Err((State::DigestMismatch, Retry::Never))
            ));
            let ConfigEntry::WasmArtifact(a) = &mut raw.spec.data else {
                panic!()
            };
            a.sha256 = None;
            assert!(prepare(&raw, None, "inline").await.is_ok());
        },
    )
    .await;
}

#[tokio::test]
async fn http_rotation_cancels_stale_fetch_and_reuses_ready_guest_until_identity_changes() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::vm_manager::artifacts::tests",
        "http_rotation_cancels_stale_fetch_and_reuses_ready_guest_until_identity_changes",
        "EDGION_WASM_HTTP_ROTATION_CHILD",
        "rotation",
        || async {
            use crate::plugins::http::wasm::request::WasmRequestBinding;
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let bytes = wat::parse_str(
                r#"(module (memory (export "memory") 1)
                (func (export "proxy_on_response_headers") (param i32 i32 i32) (result i32) i32.const 0))"#,
            )
            .unwrap();
            let key = "wasm-tests/http";
            let store = get_global_edgion_config_data_store();
            let apply = |signature: &str, uid: &str| {
                let raw = serde_json::from_value(json!({
                    "metadata":{"name":"http","namespace":"wasm-tests","uid":uid},
                    "spec":{"data":{"type":"WasmArtifact","config":{
                        "source":{"url":format!("http://{}/guest?sig={signature}",listener.local_addr().unwrap())},
                        "sha256":hex::encode(Sha256::digest(&bytes))
                    }}}
                }))
                .unwrap();
                store.full_set(&HashMap::from([(key.to_owned(), Arc::new(raw))]));
                snapshot().artifact(key).unwrap().clone()
            };
            async fn request(listener: &tokio::net::TcpListener, signature: &str) -> tokio::net::TcpStream {
                let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    headers.push(socket.read_u8().await.unwrap());
                }
                assert!(headers.starts_with(format!("GET /guest?sig={signature} ").as_bytes()));
                socket
            }
            let old = apply("one", "uid");
            let mut stale = request(&listener, "one").await;
            let d = deployment(&["http"], "consumer");
            publish(&[], std::slice::from_ref(&d), &HashSet::new(), || {});
            let pending = WasmRequestBinding::pending_with(Arc::new(()), d.select_for_request());
            let next = apply("two", "uid");
            let mut fresh = request(&listener, "two").await;
            assert!(!Arc::ptr_eq(&old, &next));
            let mut response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            )
            .into_bytes();
            response.extend_from_slice(&bytes);
            let _ = stale.write_all(&response).await;
            fresh.write_all(&response).await.unwrap();
            wait_until(|| d.select().is_some()).await;
            let ready = d.select().unwrap();
            assert!(old.compiled.load().is_none());
            assert!(
                matches!(
                    pending.take_for_response(100, |_| panic!("unavailable guest activated")),
                    Err("load")
                ),
                "a cold request must retain its original miss"
            );
            assert!(Arc::ptr_eq(&next, &apply("three", "uid")));
            assert!(Arc::ptr_eq(&ready, &d.select().unwrap()));
            let replacement = apply("four", "new-owner");
            assert!(!Arc::ptr_eq(&replacement, &next));
            assert!(d.select().is_none(), "new owner cannot inherit ready code");
            let _new_request = request(&listener, "four").await;
            store.full_set(&HashMap::new());
            publish(&[d], &[], &HashSet::new(), || {});
        },
    )
    .await;
}

#[tokio::test]
async fn ready_artifacts_revoke_malformed_ca_and_recover_on_tls_repair() {
    crate::test_subprocess::assert_in_subprocess_async(
        "plugins::http::wasm::vm_manager::artifacts::tests",
        "ready_artifacts_revoke_malformed_ca_and_recover_on_tls_repair",
        "EDGION_WASM_TLS_ROTATION_CHILD",
        "rotation",
        exercise_tls_rotation,
    )
    .await;
}

async fn exercise_tls_rotation() {
    use super::super::tests::wasm_tls_owner;
    use edgion_common::link_sys_core::outbound_tls::test_util::snapshot as tls_snapshot;
    use edgion_resources::resources::common::{OutboundTlsConfig, TlsConfig};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn tls(raw: &mut EdgionConfigData) -> &mut TlsConfig {
        let ConfigEntry::WasmArtifact(a) = &mut raw.spec.data else {
            panic!()
        };
        a.source.fetch.as_mut().unwrap().tls.as_mut().unwrap()
    }
    fn replace_ca(ca: &mut k8s_openapi::api::core::v1::Secret, pem: &[u8]) {
        ca.data
            .as_mut()
            .unwrap()
            .insert("ca.crt".into(), k8s_openapi::ByteString(pem.to_vec()));
    }

    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key.into())
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bytes = wat::parse_str(
        r#"(module (memory (export "memory") 1)
        (func (export "proxy_on_response_headers") (param i32 i32 i32) (result i32) i32.const 0))"#,
    )
    .unwrap();
    let (mut local, _, _) = wasm_tls_owner();
    local.metadata.namespace = Some("default".into());
    let ConfigEntry::WasmArtifact(a) = &mut local.spec.data else {
        panic!()
    };
    a.source.url = Some(format!("https://{}/guest", listener.local_addr().unwrap()));
    a.sha256 = Some(hex::encode(Sha256::digest(&bytes)));
    replace_ca(
        &mut tls(&mut local).resolved_ca_certificates.as_mut().unwrap()[0],
        cert.cert.pem().as_bytes(),
    );

    let mut inherited = local.clone();
    inherited.metadata.name = Some("inherited".into());
    inherited.metadata.uid = Some("inherited-uid".into());
    let local_tls = tls(&mut inherited);
    let mut policy = OutboundTlsConfig {
        verify: true,
        validation: local_tls.outbound.validation.take(),
        resolved_ca_certificates: local_tls.resolved_ca_certificates.take(),
        ..Default::default()
    };
    policy
        .validation
        .as_mut()
        .unwrap()
        .ca_certificate_refs
        .as_mut()
        .unwrap()[0]
        .namespace = Some("default".into());
    let valid = tls_snapshot(policy.clone());
    replace_ca(
        &mut policy.resolved_ca_certificates.as_mut().unwrap()[0],
        b"malformed CA PEM",
    );
    let broken = tls_snapshot(policy);
    let previous = outbound_global_default();
    set_outbound_global_default(valid.clone());

    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let headers = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                bytes.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(&bytes).await.unwrap();
            stream.flush().await.unwrap();
        }
    });

    let store = get_global_edgion_config_data_store();
    let apply = |local: &EdgionConfigData| {
        store.full_set(&HashMap::from([
            ("default/wasm-test".to_owned(), Arc::new(local.clone())),
            ("default/inherited".to_owned(), Arc::new(inherited.clone())),
        ]))
    };
    apply(&local);
    let local_guest = deployment_in(&["wasm-test"], "local-consumer", Some("default"));
    let inherited_guest = deployment_in(&["inherited"], "global-consumer", Some("default"));
    let active = [local_guest.clone(), inherited_guest.clone()];
    publish(&[], &active, &HashSet::new(), || {});
    wait_until(|| local_guest.select().is_some() && inherited_guest.select().is_some()).await;
    let local_pin = local_guest.select().unwrap();
    let inherited_pin = inherited_guest.select().unwrap();

    // No ConfigData update occurs during either global transition.
    set_outbound_global_default(broken);
    store.refresh_artifacts();
    assert!(snapshot().artifact("default/inherited").is_none());
    assert!(inherited_guest.select().is_none());
    assert!(Arc::ptr_eq(&local_pin, &local_guest.select().unwrap()));
    set_outbound_global_default(valid);
    store.refresh_artifacts();
    wait_until(|| inherited_guest.select().is_some()).await;
    let restored = inherited_guest.select().unwrap();
    assert!(!Arc::ptr_eq(&inherited_pin, &restored));

    let mut invalid = local.clone();
    replace_ca(
        &mut tls(&mut invalid).resolved_ca_certificates.as_mut().unwrap()[0],
        b"malformed CA PEM",
    );
    apply(&invalid);
    assert!(snapshot().artifact("default/wasm-test").is_none());
    assert!(local_guest.select().is_none());
    assert!(Arc::ptr_eq(&restored, &inherited_guest.select().unwrap()));
    apply(&local);
    wait_until(|| local_guest.select().is_some()).await;
    assert!(!Arc::ptr_eq(&local_pin, &local_guest.select().unwrap()));
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("four artifact fetches")
        .unwrap();
    publish(&active, &[], &HashSet::new(), || {});
    store.full_set(&HashMap::new());
    set_outbound_global_default(previous);
}
