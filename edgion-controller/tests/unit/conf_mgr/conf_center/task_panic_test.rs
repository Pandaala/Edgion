use std::io::{Read, Seek};

use edgion_common::observe::{
    cardinality_guard::CardinalityMode,
    metrics_api::{RecorderConfig, TestRecorder},
};

use super::*;

#[test]
fn task_panic_is_counted_and_logged_once_even_when_the_supervisor_returns_an_error() {
    let recorder = TestRecorder::new(RecorderConfig {
        service: "controller",
        idle_timeout_secs: 0,
        histogram_buckets: &[],
        cardinality_cap: 100,
        cardinality_mode: CardinalityMode::Enforce,
    })
    .unwrap();
    let check_count = |expected: u64| {
        let output = recorder.render();
        let sample = output.lines().find(|line| line.starts_with(RESOURCE_TASK_PANICS_TOTAL));
        assert_eq!(
            sample
                .and_then(|line| line.split_whitespace().last())
                .and_then(|value| value.parse().ok()),
            Some(expected)
        );
    };
    let mut logs = tempfile::tempfile().unwrap();
    let sink = logs.try_clone().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .without_time()
        .with_writer(move || sink.try_clone().unwrap())
        .finish();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    tracing::subscriber::with_default(subscriber, || {
        recorder.with(|| {
            rt.block_on(async {
                let (armed, baseline) = tokio::sync::oneshot::channel();
                let (trigger, proceed) = tokio::sync::oneshot::channel();
                let supervisor = tokio::spawn(observe_controller("filesystem", "Secret", async move {
                    let worker = tokio::spawn(observe_worker("filesystem", "Secret", async move {
                        armed.send(()).unwrap();
                        proceed.await.unwrap();
                        panic!("private test payload");
                    }));
                    worker.await
                }));
                baseline.await.unwrap();
                check_count(0);
                trigger.send(()).unwrap();
                assert!(supervisor.await.unwrap().unwrap_err().is_panic());
                check_count(1);

                let (started, running) = tokio::sync::oneshot::channel();
                let cancelled = tokio::spawn(observe_controller("etcd", "Secret", async move {
                    started.send(()).unwrap();
                    std::future::pending::<()>().await;
                }));
                running.await.unwrap();
                cancelled.abort();
                assert!(cancelled.await.unwrap_err().is_cancelled());
                check_count(1);
            })
        });
    });
    logs.rewind().unwrap();
    let mut output = String::new();
    logs.read_to_string(&mut output).unwrap();
    let events: Vec<serde_json::Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|event: &serde_json::Value| event["fields"]["event"] == "resource_task_panic")
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["level"], "ERROR");
    assert_eq!(events[0]["fields"]["kind"], "Secret");
    assert_eq!(events[0]["fields"]["backend"], "filesystem");
    assert_eq!(events[0]["fields"]["task_role"], "worker");
    assert!(!events[0].to_string().contains("private test payload"));
}
