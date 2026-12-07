use super::*;
use edgion_common::observe::{
    cardinality_guard::CardinalityMode,
    metrics_api::{RecorderConfig, TestRecorder},
};

fn isolated_metrics() -> (ControllerMetrics, TestRecorder) {
    let recorder = TestRecorder::new(RecorderConfig {
        service: "test",
        idle_timeout_secs: 0,
        histogram_buckets: &[],
        cardinality_cap: 10000,
        cardinality_mode: CardinalityMode::Enforce,
    })
    .unwrap();
    let owner = recorder.with(ControllerMetrics::new);
    (owner, recorder)
}

fn active(handle: &TestRecorder) -> f64 {
    let output = handle.render();
    output
        .lines()
        .find(|line| line.starts_with("edgion_controller_active{"))
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("active controller gauge must be registered")
        .parse()
        .unwrap()
}

#[tokio::test]
async fn backlog_scrapes_follow_the_registered_processor_and_clear_retired_series() {
    use crate::conf_mgr::sync_runtime::resource_processor::{handlers::ConfigMapHandler, ResourceProcessor};
    use crate::conf_mgr::ControllerRuntime;
    use std::sync::Arc;

    let (_, recorder) = isolated_metrics();
    let mut gauges = recorder.with(|| WorkqueueGauges::new(false));
    let runtime = Arc::new(ControllerRuntime::new());
    let processor = || {
        Arc::new(ResourceProcessor::new(
            "ConfigMap",
            200,
            Arc::new(ConfigMapHandler::new()),
            runtime.clone(),
        ))
    };
    let old = processor();
    runtime.processor_registry.register(old.clone());
    let queue = old.workqueue();
    queue.enqueue("a".to_string()).await;
    queue
        .enqueue_after("a".to_string(), std::time::Duration::from_secs(600), Default::default())
        .await;
    queue
        .enqueue_after("b".to_string(), std::time::Duration::from_secs(600), Default::default())
        .await;

    let mut check = |ready: bool, backlog: usize, ready_depth: usize, delayed_depth: usize| {
        recorder.with(|| gauges.sample(&runtime.processor_registry, ready));
        let rendered = recorder.render();
        for (name, value) in [(names::WORKQUEUE_BACKLOG, backlog), (names::SYNC_READY, ready as usize)] {
            let samples: Vec<_> = rendered.lines().filter(|line| line.starts_with(name)).collect();
            assert_eq!(samples.len(), 1, "{rendered}");
            assert_eq!(samples[0].split_whitespace().last(), Some(value.to_string().as_str()));
            if name == names::SYNC_READY {
                assert!(samples[0].contains("leader_election=\"disabled\""));
            }
            if name == names::WORKQUEUE_BACKLOG {
                assert!(samples[0].contains("kind=\"ConfigMap\""));
            }
        }
        for (stage, value) in [("ready", ready_depth), ("delayed", delayed_depth)] {
            let sample = rendered
                .lines()
                .find(|line| {
                    line.starts_with(names::WORKQUEUE_DEPTH)
                        && line.contains(&format!("stage=\"{stage}\""))
                        && line.contains("kind=\"ConfigMap\"")
                })
                .unwrap();
            assert_eq!(sample.split_whitespace().last(), Some(value.to_string().as_str()));
        }
    };
    check(false, 2, 1, 2);
    let replacement = processor();
    replacement.workqueue().enqueue("c".to_string()).await;
    runtime.processor_registry.register(replacement);
    check(true, 1, 1, 0);
    runtime.processor_registry.clear_processors();
    check(false, 0, 0, 0);
}

#[test]
fn status_writes_collect_all_backends_and_reject_dynamic_backend_labels() {
    let recorder = TestRecorder::new(RecorderConfig {
        service: "test",
        idle_timeout_secs: 0,
        histogram_buckets: &[],
        cardinality_cap: 2,
        cardinality_mode: CardinalityMode::Enforce,
    })
    .unwrap();
    recorder.with(|| {
        for backend in ["kubernetes", "filesystem", "etcd"] {
            record_status_write("HTTPRoute", backend);
            record_status_write("HTTPRoute", backend);
            record_status_write_error("HTTPRoute", backend);
        }
        let admitted = recorder.stats().admission_count;
        assert_eq!(admitted, 8, "six fixed tuples plus two guard self metrics");
        for backend in ["", "etcd-epoch-123", "tenant-backend-123", "http://127.0.0.1"] {
            record_status_write("HTTPRoute", backend);
            record_status_write_error("HTTPRoute", backend);
        }
        assert_eq!(recorder.stats().admission_count, admitted);

        let output = recorder.render();
        let prefix = format!("{}{{", names::STATUS_WRITES_TOTAL);
        let samples: Vec<_> = output.lines().filter(|line| line.starts_with(&prefix)).collect();
        assert_eq!(samples.len(), 6, "only legal fixed tuples may export: {output}");
        for backend in ["kubernetes", "filesystem", "etcd"] {
            for (result, expected) in [("success", "2"), ("error", "1")] {
                let sample = samples
                    .iter()
                    .find(|line| {
                        line.contains("kind=\"HTTPRoute\"")
                            && line.contains(&format!("backend=\"{backend}\""))
                            && line.contains(&format!("result=\"{result}\""))
                    })
                    .unwrap_or_else(|| panic!("missing {backend}/{result} sample: {output}"));
                assert_eq!(sample.split_whitespace().last(), Some(expected));
            }
        }
    });
}

#[test]
fn active_scopes_restore_their_own_contribution() {
    let (owner, handle) = isolated_metrics();
    let baseline = owner.active_controller();
    assert_eq!(active(&handle), 1.0);
    let first = owner.active_controller();
    let second = owner.active_controller();
    assert_eq!(active(&handle), 3.0);
    drop(first);
    assert_eq!(active(&handle), 2.0);
    drop(second);
    assert_eq!(active(&handle), 1.0);
    drop(baseline);
    assert_eq!(active(&handle), 0.0);
}

#[tokio::test]
async fn unpolled_and_started_future_destruction_preserve_baseline() {
    let (owner, handle) = isolated_metrics();
    let _baseline = owner.active_controller();
    let pending_run = || async {
        let _active = owner.active_controller();
        std::future::pending::<()>().await;
    };
    let unpolled = pending_run();
    assert_eq!(active(&handle), 1.0);
    drop(unpolled);
    assert_eq!(active(&handle), 1.0);

    let mut started = Box::pin(pending_run());
    assert!(futures::poll!(&mut started).is_pending());
    assert_eq!(active(&handle), 2.0);
    drop(started);
    assert_eq!(active(&handle), 1.0);
}

#[tokio::test]
async fn task_abort_restores_baseline_after_future_destruction() {
    let (owner, handle) = isolated_metrics();
    let owner = std::sync::Arc::new(owner);
    let _baseline = owner.active_controller();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let task_owner = owner.clone();
    let task = tokio::spawn(async move {
        let _active = task_owner.active_controller();
        started_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(1), started_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active(&handle), 2.0);
    task.abort();
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .unwrap();
    assert!(result.unwrap_err().is_cancelled());
    assert_eq!(active(&handle), 1.0);
}

#[test]
#[cfg(panic = "unwind")]
fn unwind_restores_baseline() {
    let (owner, handle) = isolated_metrics();
    let _baseline = owner.active_controller();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _active = owner.active_controller();
        assert_eq!(active(&handle), 2.0);
        panic!("simulated controller unwind");
    }));
    assert!(result.is_err());
    assert_eq!(active(&handle), 1.0);
}
