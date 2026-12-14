use super::*;
use crate::plugins::runtime::edgion_config_data::{get_global_edgion_config_data_store, EdgionConfigDataStore};
use edgion_common::conf_sync::traits::ConfHandler;
use edgion_resources::{refs::plugin_fields::PreparedPluginReferences, EdgionPlugins};
use serde_json::json;
use std::collections::{HashMap, HashSet};

fn artifact(name: &str) -> EdgionConfigData {
    serde_json::from_value(json!({"metadata":{"name":name,"namespace":"wasm-tests","uid":"uid-1"},
        "spec":{"data":{"type":"WasmArtifact","config":{"url":"http://example.invalid/guest","sha256":"a".repeat(64)}}}
    }))
    .unwrap()
}

#[test]
fn wasm_artifact_secret_url_rotation_and_withdrawal() {
    let make = |url: Option<&str>| -> EdgionConfigData {
        serde_json::from_value(json!({"metadata":{"name":"private","namespace":"apps","uid":"one"},
        "spec":{"data":{"type":"WasmArtifact","config":{"urlSecretRef":{"name":"signed","key":"url"},
            "resolvedUrl":url,"sha256":"a".repeat(64)}}}}))
        .unwrap()
    };
    let first = make(Some("https://host/module?signature=1"));
    let slot = Slot::reconcile(&first, None).unwrap();
    assert!(Arc::ptr_eq(&slot, &Slot::reconcile(&first, Some(&slot)).unwrap()));
    let mut public = first.clone();
    let ConfigEntry::WasmArtifact(a) = &mut public.spec.data else {
        panic!()
    };
    a.url = a.resolved_url.take();
    a.url_secret_ref = None;
    let public_slot = Slot::reconcile(&public, Some(&slot)).unwrap();
    assert!(!Arc::ptr_eq(&slot, &public_slot));
    assert!(!Arc::ptr_eq(
        &public_slot,
        &Slot::reconcile(&first, Some(&public_slot)).unwrap()
    ));
    let next = make(Some("https://host/module?signature=2"));
    assert!(!Arc::ptr_eq(&slot, &Slot::reconcile(&next, Some(&slot)).unwrap()));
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
    raw.spec.active = Some("invalid".into());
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
    let ConfigEntry::WasmArtifact(a) = &raw.spec.data else {
        panic!()
    };
    for (tls, reuse) in [
        (None, true),
        (Some(json!({"enabled":false})), true),
        (Some(json!({"enabled":true})), false),
        (Some(json!({"enabled":true,"verify":true})), true),
    ] {
        let mut a = a.clone();
        a.url = Some("https://example.invalid/guest".into());
        a.fetch = Some(WasmFetchSpec {
            timeout_ms: 1000,
            tls: tls.map(|v| serde_json::from_value(v).unwrap()),
            ..Default::default()
        });
        let first = Slot::with_defaults(&raw, &a, None, defaults(true)).unwrap();
        let second = Slot::with_defaults(&raw, &a, Some(&first), defaults(false)).unwrap();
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
