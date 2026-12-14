//! Unit tests for `status_metrics.rs` (see `super`).
use super::*;

mod classify_tests {
    use super::*;

    fn c(t: &str, s: &str) -> Condition {
        Condition {
            type_: t.into(),
            status: s.into(),
        }
    }

    #[test]
    fn err_and_warn_coexist_both_preserved() {
        let cs = vec![c("Accepted", "False"), c("Ready", "False")];
        let (err, warn) = classify(&cs).unwrap();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].type_, "Accepted");
        assert_eq!(warn.len(), 1);
        assert_eq!(warn[0].type_, "Ready");
    }

    #[test]
    fn unknown_type_is_ignored() {
        let cs = vec![c("SomethingElse", "False"), c("Accepted", "True")];
        assert!(classify(&cs).is_none());
    }

    /// `UnknownConfigFields=True` must NOT be classified into
    /// either the err or warn list, so a resource carrying only this
    /// condition produces no `edgion_controller_resource_abnormal` series.
    /// An operator typo is not resource ill-health, and the config still
    /// syncs unchanged.
    #[test]
    fn unknown_config_fields_true_produces_no_series() {
        let conds = vec![c("UnknownConfigFields", "True")];
        assert!(
            classify(&conds).is_none(),
            "UnknownConfigFields must never be classified into the abnormal gauge"
        );
    }
}

mod scan_conditions_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn controller_observations_nested_conditions_are_scanned() {
        let resource = json!({"status": {"controllers": [
            {"controllerName": "example/a",
             "status": {"conditions": [{"type": "ResolvedRefs", "status": "False"}]}},
            {"controllerName": "example/b",
             "status": {"conditions": [{"type": "Accepted", "status": "True"}]}}
        ]}});
        let conditions = scan_conditions(&resource);
        assert_eq!(conditions.len(), 2);
        let (errors, _) = classify(&conditions).unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].type_, "ResolvedRefs");
    }

    #[test]
    fn gateway_top_level_plus_listeners() {
        let j = json!({
            "status": {
                "conditions": [{"type": "Accepted", "status": "True"}],
                "listeners": [
                    {"name": "http", "conditions": [
                        {"type": "Programmed", "status": "False"},
                        {"type": "Conflicted", "status": "True"}
                    ]}
                ]
            }
        });
        let conds = scan_conditions(&j);
        assert_eq!(conds.len(), 3);
        let types: Vec<&str> = conds.iter().map(|c| c.type_.as_str()).collect();
        assert!(types.contains(&"Accepted"));
        assert!(types.contains(&"Programmed"));
        assert!(types.contains(&"Conflicted"));
    }
}

mod render_tests {
    use super::*;

    #[test]
    fn label_values_escape_backslash_and_quote() {
        let entries = vec![Entry {
            kind: "HTTPRoute",
            namespace: "n\"s".into(),
            name: "back\\slash".into(),
            err_conditions: vec![ConditionRef {
                type_: "Accepted".into(),
                status: "False".into(),
            }],
            warn_conditions: vec![],
            max_conditions_len: 1,
        }];
        let out = render_snapshot(&entries);
        assert!(out.contains(r#"namespace="n\"s""#));
        assert!(out.contains(r#"name="back\\slash""#));
    }
}

mod registration_tests {
    use super::*;
    use crate::conf_mgr::sync_runtime::resource_processor::raw_store::{LocalRawStore, RawStore};
    use serde::Serialize;
    use std::sync::Arc;

    #[tokio::test]
    async fn wasm_artifact_abnormal_uses_processed_conditions_until_recovery_or_deletion() {
        use crate::conf_mgr::sync_runtime::resource_processor::{handlers::EdgionConfigDataHandler, ResourceProcessor};
        use crate::conf_mgr::ControllerRuntime;
        use serde_json::json;

        const KEY: &str = "apps/module";
        let runtime = Arc::new(ControllerRuntime::default());
        let processor = ResourceProcessor::new(
            "EdgionConfigData",
            10,
            Arc::new(EdgionConfigDataHandler::default()),
            runtime.clone(),
        );
        let raw = Arc::new(LocalRawStore::new());
        processor.set_raw_store(raw.clone());
        let spec: EdgionConfigData = serde_json::from_value(json!({
            "metadata":{"namespace":"apps","name":"module"},
            "spec":{"data":{"type":"WasmArtifact","config":{"sha256":"a".repeat(64),
                "source":{"urlSecretRef":{"name":"private-url","key":"signed"}}}}}
        }))
        .unwrap();
        raw.upsert(KEY.into(), Arc::new(spec.clone()));
        processor.on_init_apply(spec.clone(), None).await;
        processor.on_init_done();
        let render = || {
            let mut out = BoundedEntries::new(10);
            render_local_config_data(raw.as_ref(), &processor, &mut out);
            render_snapshot(&out.into_sorted_vec())
        };
        assert!(raw.get(KEY).unwrap().status.is_none());
        let missing = render();
        assert_eq!(missing.lines().filter(|line| line.starts_with(METRIC_NAME)).count(), 1);
        assert!(missing.contains(r#"kind="EdgionConfigData",namespace="apps",name="module""#));
        assert!(missing.contains(r#"ResolvedRefs\",\"status\":\"False"#));
        assert!(!missing.contains("private-url"));

        let secret = serde_json::from_value(json!({
            "metadata":{"namespace":"apps","name":"private-url"},
            "data":{"signed":"aHR0cHM6Ly9leGFtcGxlLmNvbS9maWxl"}
        }))
        .unwrap();
        runtime
            .secret_store
            .replace_all(HashMap::from([("apps/private-url".into(), secret)]));
        processor
            .process_work_item(KEY, Some(spec.clone()), None, Default::default())
            .await;
        assert!(render().is_empty());
        runtime.secret_store.replace_all(HashMap::new());
        processor
            .process_work_item(KEY, Some(spec), None, Default::default())
            .await;
        assert_eq!(render(), missing);
        raw.remove(KEY);
        assert!(render().is_empty(), "raw removal precedes worker deletion");
        processor.process_work_item(KEY, None, None, Default::default()).await;
        assert!(render().is_empty());
    }

    #[derive(Clone, Debug, Serialize)]
    struct FakeRoute {
        metadata: FakeMeta,
        status: FakeStatus,
    }
    #[derive(Clone, Debug, Serialize)]
    struct FakeMeta {
        namespace: String,
        name: String,
    }
    #[derive(Clone, Debug, Serialize)]
    struct FakeStatus {
        conditions: Vec<FakeCond>,
    }
    #[derive(Clone, Debug, Serialize)]
    struct FakeCond {
        #[serde(rename = "type")]
        type_: String,
        status: String,
    }

    fn mk(ns: &str, name: &str, type_: &str, status: &str) -> Arc<FakeRoute> {
        Arc::new(FakeRoute {
            metadata: FakeMeta {
                namespace: ns.into(),
                name: name.into(),
            },
            status: FakeStatus {
                conditions: vec![FakeCond {
                    type_: type_.into(),
                    status: status.into(),
                }],
            },
        })
    }

    #[test]
    fn render_kind_emits_entries_only_for_abnormal_resources() {
        let _guard = super::TEST_MUTEX.lock();
        renderers_slot().lock().clear();
        snapshot_slot().store(Arc::new(Vec::new()));
        let store: Arc<dyn RawStore<FakeRoute>> = Arc::new({
            let s = LocalRawStore::<FakeRoute>::new();
            s.upsert("default/bad".into(), mk("default", "bad", "Accepted", "False"));
            s.upsert("default/good".into(), mk("default", "good", "Accepted", "True"));
            s.upsert("default/warn".into(), mk("default", "warn", "Ready", "False"));
            s
        });

        let mut buf = BoundedEntries::new(1000);
        render_kind("FakeRoute", store.snapshot(), &mut buf);
        let buf = buf.into_sorted_vec();

        assert_eq!(buf.len(), 2);
        let bad = buf.iter().find(|e| e.name == "bad").unwrap();
        assert_eq!(bad.err_conditions.len(), 1);
        assert_eq!(bad.err_conditions[0].type_, "Accepted");
        assert!(bad.warn_conditions.is_empty());
        assert_eq!(bad.kind, "FakeRoute");
        let warn = buf.iter().find(|e| e.name == "warn").unwrap();
        assert!(warn.err_conditions.is_empty());
        assert_eq!(warn.warn_conditions.len(), 1);
        assert_eq!(warn.warn_conditions[0].type_, "Ready");
    }

    #[test]
    fn conditions_max_emits_only_for_bloated_resources() {
        let _guard = super::TEST_MUTEX.lock();
        set_status_conditions_threshold(20);

        // A clean-but-bloated resource: 25 all-`True` conditions in one array
        // (the status-write-loop symptom). `classify` ignores it (no triggers),
        // so only the conditions-max path can catch it.
        let bloated = Arc::new(FakeRoute {
            metadata: FakeMeta {
                namespace: "default".into(),
                name: "loopy".into(),
            },
            status: FakeStatus {
                conditions: (0..25)
                    .map(|i| FakeCond {
                        type_: format!("Accepted{i}"),
                        status: "True".into(),
                    })
                    .collect(),
            },
        });
        let store: Arc<dyn RawStore<FakeRoute>> = Arc::new({
            let s = LocalRawStore::<FakeRoute>::new();
            s.upsert("default/loopy".into(), bloated);
            s.upsert("default/normal".into(), mk("default", "normal", "Accepted", "True"));
            s
        });

        let mut buf = BoundedEntries::new(1000);
        render_kind("FakeRoute", store.snapshot(), &mut buf);
        let buf = buf.into_sorted_vec();

        // Only the bloated resource yields an Entry; the normal one is clean and small.
        assert_eq!(buf.len(), 1);
        let e = &buf[0];
        assert_eq!(e.name, "loopy");
        assert_eq!(e.max_conditions_len, 25);
        assert!(e.err_conditions.is_empty() && e.warn_conditions.is_empty());

        // It renders as conditions_max (value = length) and NOT as resource_abnormal.
        let cond = render_conditions_max(&buf);
        assert!(
            cond.contains(
                "edgion_controller_status_conditions_max{kind=\"FakeRoute\",namespace=\"default\",name=\"loopy\"} 25"
            ),
            "expected conditions_max series, got:\n{cond}"
        );
        assert!(
            render_snapshot(&buf).is_empty(),
            "a clean-but-bloated resource must not emit resource_abnormal"
        );
    }
}

mod snapshot_loop_tests {
    use super::*;
    use crate::conf_mgr::sync_runtime::resource_processor::raw_store::LocalRawStore;
    use serde::Serialize;
    use std::sync::Arc;

    #[derive(Clone, Serialize)]
    struct Dummy {
        metadata: Meta,
        status: St,
    }
    #[derive(Clone, Serialize)]
    struct Meta {
        namespace: String,
        name: String,
    }
    #[derive(Clone, Serialize)]
    struct St {
        conditions: Vec<Cond>,
    }
    #[derive(Clone, Serialize)]
    struct Cond {
        #[serde(rename = "type")]
        type_: String,
        status: String,
    }

    fn reset() {
        let mut g = renderers_slot().lock();
        g.clear();
        snapshot_slot().store(Arc::new(Vec::new()));
        // Restore default hard cap in case a previous test changed it.
        set_hard_cap(1000);
    }

    fn new_dummy(ns: &str, name: &str, type_: &str, status: &str) -> Arc<Dummy> {
        Arc::new(Dummy {
            metadata: Meta {
                namespace: ns.into(),
                name: name.into(),
            },
            status: St {
                conditions: vec![Cond {
                    type_: type_.into(),
                    status: status.into(),
                }],
            },
        })
    }

    /// Guards against the conf_center-reload duplication bug: a second
    /// `register_status_renderer` call for the same kind must replace the
    /// prior renderer (and drop its Arc to the old RawStore), NOT append.
    /// Otherwise every reload would double the number of entries each kind
    /// contributes per tick.
    #[test]
    fn re_registering_same_kind_replaces_old_renderer() {
        let _guard = super::TEST_MUTEX.lock();
        reset();

        // First registration: one abnormal resource named "old".
        let old_store = Arc::new(LocalRawStore::<Dummy>::new());
        old_store.upsert("a/old".into(), new_dummy("a", "old", "Accepted", "False"));
        register_status_renderer::<Dummy>("Dummy", old_store.clone());
        assert_eq!(Arc::strong_count(&old_store), 2);

        // Simulated reload: second registration for the SAME kind with a
        // freshly-constructed store exposing a differently-named resource.
        let new_store = Arc::new(LocalRawStore::<Dummy>::new());
        new_store.upsert("a/new".into(), new_dummy("a", "new", "Accepted", "False"));
        register_status_renderer::<Dummy>("Dummy", new_store.clone());
        assert_eq!(Arc::strong_count(&old_store), 1);

        snapshot_once();
        let snap = snapshot_slot().load();
        // If the bug came back, len would be 2 (one entry per store)
        // AND both "old" and "new" would appear.
        assert_eq!(
            snap.len(),
            1,
            "expected exactly 1 entry (old renderer replaced); got {} entries = {:?}",
            snap.len(),
            snap.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        );
        assert_eq!(snap[0].name, "new");
    }

    #[test]
    fn snapshot_once_propagates_renderer_panic_but_outer_loop_isolates_it() {
        let _guard = super::TEST_MUTEX.lock();
        reset();
        let previous = Arc::new(vec![super::entry("previous")]);
        snapshot_slot().store(previous.clone());
        // Register a panicking renderer.
        renderers_slot().lock().insert(
            "PanickingFake",
            Box::new(|buf: &mut BoundedEntries| {
                buf.push(super::entry("partial"));
                panic!("synthetic panic");
            }),
        );
        // New contract: panics propagate out of snapshot_once; the outer
        // `spawn_snapshot_loop` task wraps each call in catch_unwind so
        // the background loop survives.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(snapshot_once));
        assert!(result.is_err(), "panic should propagate out of snapshot_once");
        assert!(Arc::ptr_eq(&previous, &snapshot_slot().load_full()));
        reset();
    }
}

mod perf_tests {
    use super::*;
    use crate::conf_mgr::sync_runtime::resource_processor::raw_store::LocalRawStore;
    use serde::Serialize;
    use std::sync::Arc;
    use std::time::Instant;

    #[derive(Clone, Serialize)]
    struct Mock {
        metadata: M,
        status: S,
    }
    #[derive(Clone, Serialize)]
    struct M {
        namespace: String,
        name: String,
    }
    #[derive(Clone, Serialize)]
    struct S {
        parents: Vec<P>,
    }
    #[derive(Clone, Serialize)]
    struct P {
        conditions: Vec<C>,
    }
    #[derive(Clone, Serialize)]
    struct C {
        #[serde(rename = "type")]
        type_: String,
        status: String,
    }

    fn reset() {
        renderers_slot().lock().clear();
        snapshot_slot().store(Arc::new(Vec::new()));
        set_hard_cap(1000);
    }

    #[test]
    fn snapshot_1000_routes_under_500ms() {
        let _guard = super::TEST_MUTEX.lock();
        reset();
        let store = Arc::new(LocalRawStore::<Mock>::new());
        for i in 0..1000 {
            let conds = vec![
                C {
                    type_: "Accepted".into(),
                    status: "True".into(),
                },
                C {
                    type_: "ResolvedRefs".into(),
                    status: if i % 5 == 0 { "False".into() } else { "True".into() },
                },
            ];
            let obj = Arc::new(Mock {
                metadata: M {
                    namespace: "ns".into(),
                    name: format!("r{}", i),
                },
                status: S {
                    parents: vec![P { conditions: conds }],
                },
            });
            store.upsert(format!("ns/r{}", i), obj);
        }
        register_status_renderer::<Mock>("Mock", store);

        let t = Instant::now();
        snapshot_once();
        let elapsed = Instant::now().saturating_duration_since(t);
        assert!(
            elapsed.as_millis() < 500,
            "snapshot_once with 1000 routes took {}ms (limit 500ms) — scan_conditions may have regressed",
            elapsed.as_millis()
        );

        let snap = snapshot_slot().load();
        assert_eq!(snap.len(), 200);
    }
}

fn entry(name: &str) -> Entry {
    Entry {
        kind: "HTTPRoute",
        namespace: "default".to_string(),
        name: name.to_string(),
        err_conditions: vec![],
        warn_conditions: vec![],
        max_conditions_len: 0,
    }
}

#[test]
fn bounded_entries_match_full_sort_with_all_ordering_ties_and_duplicates() {
    let base = entry("same");
    let mut entries = vec![base.clone(), base.clone()];
    let mut different_kind = base.clone();
    different_kind.kind = "Gateway";
    entries.push(different_kind);
    let mut different_namespace = base.clone();
    different_namespace.namespace = "other".to_string();
    entries.push(different_namespace);
    entries.push(entry("other"));
    for err_type in ["Accepted", "ResolvedRefs"] {
        for err_status in ["False", "True"] {
            for warn_type in ["PartiallyInvalid", "Ready"] {
                for warn_status in ["False", "True"] {
                    for count in [1, 20, 30] {
                        let mut candidate = base.clone();
                        candidate.err_conditions.push(ConditionRef {
                            type_: err_type.to_string(),
                            status: err_status.to_string(),
                        });
                        candidate.warn_conditions.push(ConditionRef {
                            type_: warn_type.to_string(),
                            status: warn_status.to_string(),
                        });
                        candidate.max_conditions_len = count;
                        entries.push(candidate.clone());
                        candidate.warn_conditions.push(ConditionRef {
                            type_: "Ready".to_string(),
                            status: "False".to_string(),
                        });
                        entries.push(candidate.clone());
                        candidate.err_conditions.push(ConditionRef {
                            type_: "Conflicted".to_string(),
                            status: "True".to_string(),
                        });
                        entries.push(candidate);
                    }
                }
            }
        }
    }
    let mut sorted = entries.clone();
    sorted.sort();
    let mut reverse = entries.clone();
    reverse.reverse();
    let mut shuffled = entries.clone();
    for index in (1..shuffled.len()).rev() {
        shuffled.swap(index, (index * 37 + 11) % (index + 1));
    }
    for cap in [0, 1, 2, 5, 40, entries.len() - 1, entries.len(), entries.len() + 1] {
        let expected = &sorted[..cap.min(sorted.len())];
        for input in [&entries, &reverse, &shuffled] {
            let mut collector = BoundedEntries::new(cap);
            assert_eq!(collector.items.capacity(), 0);
            for value in input {
                collector.push(value.clone());
                assert!(collector.items.len() <= cap);
            }
            assert_eq!(collector.total, input.len());
            assert_eq!(collector.into_sorted_vec(), expected);
        }
    }
}

#[test]
fn bounded_entries_large_stream_retains_only_cap_proportional_storage() {
    let cap = 7;
    let mut collector = BoundedEntries::new(cap);
    for index in (0..10_000).rev() {
        collector.push(entry(&format!("route-{index:05}")));
        assert!(collector.items.len() <= cap);
        // Allow Vec growth slack; capacity must not scale with the full stream.
        assert!(collector.items.capacity() <= cap * 2);
    }
    assert_eq!(collector.total, 10_000);
    let retained = collector.into_sorted_vec();
    assert!(retained.capacity() <= cap * 2);
    assert_eq!(
        retained,
        (0..cap)
            .map(|index| entry(&format!("route-{index:05}")))
            .collect::<Vec<_>>()
    );
}

#[test]
fn snapshot_collection_applies_one_cap_across_all_renderers() {
    let _guard = TEST_MUTEX.lock();
    renderers_slot().lock().clear();
    set_hard_cap(2);
    for (kind, names) in [("First", ["z", "b"]), ("Second", ["a", "b"])] {
        renderers_slot().lock().insert(
            kind,
            Box::new(move |out| {
                for name in names {
                    out.push(entry(name));
                }
            }),
        );
    }
    snapshot_once();
    assert_eq!(snapshot_slot().load().as_ref(), &vec![entry("a"), entry("b")]);
    set_hard_cap(1000);
    renderers_slot().lock().clear();
    snapshot_slot().store(Arc::new(Vec::new()));
}
