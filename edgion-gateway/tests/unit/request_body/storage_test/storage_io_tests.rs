use super::tests::{capture, read_prefix, GatedReadScanner};
use super::*;
use bytes::Bytes;
use parking_lot::Mutex;
use pingora_core::protocols::http::RequestBodyBuffer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

struct BlockingHook {
    hook: Arc<dyn Fn(StorageIoOperation) + Send + Sync>,
    entered: tokio::sync::mpsc::UnboundedReceiver<()>,
    release: mpsc::Sender<()>,
}

fn blocking_hook(target: StorageIoOperation) -> BlockingHook {
    let (entered_tx, entered) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = mpsc::channel();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let blocked = Arc::new(AtomicBool::new(false));
    let hook = Arc::new(move |operation| {
        if operation != target || blocked.swap(true, Ordering::AcqRel) {
            return;
        }
        entered_tx.send(()).expect("test is waiting for blocked storage I/O");
        release_rx.lock().recv().expect("test releases blocked storage I/O");
    });
    BlockingHook { hook, entered, release }
}

async fn wait_until_entered(mut entered: tokio::sync::mpsc::UnboundedReceiver<()>) {
    tokio::time::timeout(Duration::from_secs(2), entered.recv())
        .await
        .expect("storage operation enters blocking closure")
        .expect("hook reports entry");
}

#[tokio::test]
async fn stalled_scan_returns_before_disk_release_and_keeps_worker_budget() {
    use crate::request_body::budget::{StorageBudget, TEST_BUDGET};
    for (pull, cancel) in [(true, false), (false, false), (true, true)] {
        let budget = StorageBudget::new(128, 128, 1, 1);
        let view = TEST_BUDGET
            .scope(Arc::clone(&budget), async {
                let (mut storage, view) = BodyStorage::with_storage_timeout(1, 128, Duration::from_millis(150));
                capture(&mut storage, &[b"payload"]).await;
                if pull {
                    view.prepend(Bytes::from_static(b"head")).unwrap();
                }
                view
            })
            .await;
        let gate = blocking_hook(StorageIoOperation::SnapshotRead);
        let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
            if pull {
                view.scan_read(read_prefix(128), 128).await.map(|_| ())
            } else {
                view.sha256_scan(128).await.map(|_| ())
            }
        }));
        wait_until_entered(gate.entered).await;
        if cancel {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            let result = tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                result,
                Err(BodyOperationError::Body(BodyReadError::StorageFailure))
            ));
        }
        assert!(budget.usage()[0] >= 7);
        assert_eq!(budget.usage()[1..], [7, 1, 1]);
        gate.release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while budget.usage() != [0; 4] {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

#[test]
fn queued_disk_scan_expires_without_starting_and_releases_input() {
    single_blocking_worker().block_on(async {
        let (mut storage, view) = BodyStorage::with_storage_timeout(1, 128, Duration::from_millis(150));
        capture(&mut storage, &[b"payload"]).await;
        let (release, worker) = occupy_worker().await;
        let snapshot = view.snapshot().unwrap().0;
        let owners = Arc::strong_count(&snapshot);
        let result = tokio::time::timeout(Duration::from_secs(2), view.sha256_scan(128))
            .await
            .unwrap();
        assert!(matches!(
            result,
            Err(BodyOperationError::Body(BodyReadError::StorageFailure))
        ));
        assert_eq!(Arc::strong_count(&snapshot), owners);
        release.send(()).unwrap();
        worker.await.unwrap();
        assert_eq!(view.sha256_scan(128).await.unwrap().bytes_scanned, 7);
    });
}

#[tokio::test]
async fn healthy_scan_allows_slow_parsing_between_disk_reads() {
    let (mut storage, view) = BodyStorage::with_storage_timeout(1, 200_000, Duration::from_millis(100));
    capture(&mut storage, &[&vec![b'a'; SCAN_CHUNK_SIZE * 2]]).await;
    let (first_read, first) = mpsc::sync_channel(1);
    let (release, resume) = mpsc::sync_channel(1);
    let (next_read_failed, failed) = mpsc::sync_channel(1);
    let scanner = GatedReadScanner {
        first_read,
        release: resume,
        next_read_failed,
    };
    let task = tokio::spawn(async move { view.scan_read(scanner, u64::MAX).await });
    tokio::task::spawn_blocking(move || first.recv().unwrap())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(240)).await;
    assert!(!task.is_finished());
    release.send(()).unwrap();
    assert_eq!(task.await.unwrap().unwrap().bytes_scanned, (SCAN_CHUNK_SIZE * 2) as u64);
    assert!(!failed.recv().unwrap());
}

#[test]
fn scan_worker_rejects_late_completion_without_polling_waiter() {
    let clock = ScanClock::new(Duration::from_millis(20));
    let result = clock.read(|| {
        std::thread::sleep(Duration::from_millis(35));
        Ok(())
    });
    assert!(matches!(
        result,
        Err(BodyOperationError::Body(BodyReadError::StorageFailure))
    ));
}

#[tokio::test]
async fn blocked_spill_creation_times_out_and_capture_stays_poisoned() {
    let gate = blocking_hook(StorageIoOperation::SpillCreate);
    let (mut storage, _) = BodyStorage::with_storage_timeout(1, 64, Duration::from_millis(100));
    let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
        let result = storage.write(&Bytes::from_static(b"spill")).await;
        (storage, result)
    }));

    wait_until_entered(gate.entered).await;
    let (mut storage, result) = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("capture returns within its deadline")
        .expect("capture task joins");
    assert!(result.is_err());
    assert!(matches!(storage.storage, CaptureStorage::Poisoned));
    assert_eq!(storage.captured_len, 0);
    assert!(
        storage.write(&Bytes::new()).await.is_err(),
        "an empty chunk must not hide poisoned capture state"
    );
    assert!(storage.finish().await.is_err());
    gate.release.send(()).expect("release late spill creation");
}

#[tokio::test]
async fn blocked_spill_append_does_not_commit_length_or_restore_storage() {
    let (mut storage, _) = BodyStorage::with_storage_timeout(1, 64, Duration::from_millis(100));
    storage.write(&Bytes::from_static(b"ab")).await.expect("initial spill");
    assert_eq!(storage.captured_len, 2);

    let gate = blocking_hook(StorageIoOperation::SpillWrite);
    let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
        let result = storage.write(&Bytes::from_static(b"cd")).await;
        (storage, result)
    }));
    wait_until_entered(gate.entered).await;

    let (mut storage, result) = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("append returns within its deadline")
        .expect("append task joins");
    assert!(result.is_err());
    assert_eq!(storage.captured_len, 2);
    assert!(matches!(storage.storage, CaptureStorage::Poisoned));
    assert!(storage.finish().await.is_err());
    gate.release.send(()).expect("release late append");
}

#[tokio::test]
async fn blocked_replay_read_returns_no_chunk_and_cannot_be_rewound() {
    let (mut storage, _) = BodyStorage::with_storage_timeout(1, 64, Duration::from_millis(100));
    storage.write(&Bytes::from_static(b"replay-body")).await.unwrap();
    storage.finish().await.unwrap();
    storage.rewind().await.unwrap();

    let gate = blocking_hook(StorageIoOperation::ReplayRead);
    let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
        let result = storage.next_chunk(64).await;
        (storage, result)
    }));
    wait_until_entered(gate.entered).await;

    let (mut storage, result) = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("replay returns within its deadline")
        .expect("replay task joins");
    assert!(result.is_err(), "a timed-out read must not produce a shortened chunk");
    assert_eq!(storage.replay_cursor, 0);
    assert!(
        storage.rewind().await.is_err(),
        "storage failure is permanent for this request"
    );
    gate.release.send(()).expect("release late replay read");
}

#[tokio::test]
async fn blocked_mutated_materialization_uses_the_storage_deadline() {
    let (mut storage, view) = BodyStorage::with_storage_timeout(1, 64, Duration::from_millis(100));
    storage.write(&Bytes::from_static(b"disk-body")).await.unwrap();
    storage.finish().await.unwrap();
    view.append(Bytes::from_static(b"-suffix")).unwrap();

    let gate = blocking_hook(StorageIoOperation::MaterializeRead);
    let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move { view.read_all().await }));
    wait_until_entered(gate.entered).await;

    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("materialization returns within its deadline")
        .expect("materialization task joins");
    assert_eq!(result, Err(BodyReadError::StorageFailure));
    gate.release.send(()).expect("release late materialization");
}

#[tokio::test]
async fn blocked_snapshot_read_times_out_without_advancing_the_reader() {
    let (mut storage, view) = BodyStorage::with_storage_timeout(1, 64, Duration::from_millis(100));
    storage.write(&Bytes::from_static(b"snapshot-body")).await.unwrap();
    storage.finish().await.unwrap();
    let mut reader = view.snapshot_reader().unwrap();

    let gate = blocking_hook(StorageIoOperation::SnapshotRead);
    let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
        let result = reader.next_chunk().await;
        (reader, result)
    }));
    wait_until_entered(gate.entered).await;

    let (mut reader, result) = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("snapshot read returns within its deadline")
        .expect("snapshot reader task joins");
    assert_eq!(result, Err(BodyReadError::StorageFailure));
    gate.release.send(()).expect("release late snapshot read");
    assert_eq!(
        reader.next_chunk().await.unwrap(),
        Some(Bytes::from_static(b"snapshot-body")),
        "a timed-out peek must leave the reader at the same offset"
    );
}

#[tokio::test]
async fn empty_chunk_on_healthy_spill_performs_no_storage_io() {
    let (mut storage, _) = BodyStorage::with_storage_timeout(1, 64, Duration::from_secs(1));
    storage.write(&Bytes::from_static(b"body")).await.unwrap();
    let hook: Arc<dyn Fn(StorageIoOperation) + Send + Sync> = Arc::new(|operation| {
        if operation == StorageIoOperation::SpillWrite {
            panic!("empty capture chunk submitted spill I/O");
        }
    });

    STORAGE_IO_TEST_HOOK
        .scope(hook, storage.write(&Bytes::new()))
        .await
        .expect("empty capture chunk is a no-op");
    assert_eq!(storage.captured_len, 4);
    storage.finish().await.unwrap();
    storage.rewind().await.unwrap();
    assert_eq!(storage.next_chunk(64).await.unwrap(), Some(Bytes::from_static(b"body")));
}

#[tokio::test]
async fn slow_storage_within_deadline_remains_usable() {
    let gate = blocking_hook(StorageIoOperation::SpillCreate);
    let (mut storage, _) = BodyStorage::with_storage_timeout(1, 64, Duration::from_secs(1));
    let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
        let result = storage.write(&Bytes::from_static(b"body")).await;
        (storage, result)
    }));
    wait_until_entered(gate.entered).await;
    gate.release.send(()).expect("release spill within deadline");

    let (mut storage, result) = task.await.expect("capture task joins");
    result.expect("slow storage succeeds before deadline");
    storage.finish().await.unwrap();
    storage.rewind().await.unwrap();
    let chunk = storage.next_chunk(64).await.unwrap().expect("replayed chunk");
    assert_eq!(chunk, Bytes::from_static(b"body"));
}

#[tokio::test]
async fn blocking_jobs_can_start_beyond_the_former_limit() {
    for storage in [false, true] {
        let mut jobs = tokio::task::JoinSet::new();
        let mut releases = Vec::new();
        let (started, mut ready) = tokio::sync::mpsc::unbounded_channel();
        for _ in 0..33 {
            let (release, wait) = mpsc::channel();
            releases.push(release);
            let started = started.clone();
            jobs.spawn(async move {
                let block = move || {
                    started.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(10)).unwrap();
                };
                if storage {
                    run_storage_io(Duration::from_secs(10), StorageIoOperation::SnapshotRead, move || {
                        block();
                        Ok(())
                    })
                    .await
                    .unwrap();
                } else {
                    run_blocking_scan(move || {
                        block();
                        Ok(())
                    })
                    .await
                    .unwrap();
                }
            });
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            for _ in 0..33 {
                ready.recv().await.unwrap();
            }
        })
        .await
        .expect("all jobs start before any are released");
        for release in releases {
            release.send(()).unwrap();
        }
        while let Some(job) = jobs.join_next().await {
            job.unwrap();
        }
    }
}

fn single_blocking_worker() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap()
}

async fn occupy_worker() -> (mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = mpsc::channel();
    let worker = tokio::task::spawn_blocking(move || {
        started.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    ready.await.unwrap();
    (release, worker)
}

#[test]
fn expired_queued_storage_skips_io_even_before_waiter_resumes() {
    single_blocking_worker().block_on(async {
        tokio::time::pause();
        let (release, worker) = occupy_worker().await;
        let timeout = Duration::from_secs(1);
        let ran = Arc::new(AtomicBool::new(false));
        let entered = Arc::clone(&ran);
        let mut io = Box::pin(run_storage_io(timeout, StorageIoOperation::SpillWrite, move || {
            entered.store(true, Ordering::Release);
            Ok(())
        }));
        assert!(futures::poll!(&mut io).is_pending());
        tokio::time::advance(timeout).await;
        release.send(()).unwrap();
        worker.await.unwrap();
        // Drain the single worker before polling the waiter again.
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        assert!(matches!(io.await, Err(StorageIoError::ExecutionTimeout)));
        assert!(!ran.load(Ordering::Acquire));
    });
}

#[test]
fn storage_deadline_checks_completion_when_waiter_resumes_late() {
    single_blocking_worker().block_on(async {
        tokio::time::pause();
        let timeout = Duration::from_secs(1);
        for late in [false, true] {
            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = mpsc::channel();
            let mut io = Box::pin(run_storage_io(timeout, StorageIoOperation::SnapshotRead, move || {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(42)
            }));
            assert!(futures::poll!(&mut io).is_pending());
            ready.await.unwrap();
            if late {
                tokio::time::advance(timeout).await;
            }
            release.send(()).unwrap();
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            // Both the join and timer are ready when the waiter next polls.
            tokio::time::advance(timeout).await;
            if late {
                assert!(matches!(io.await, Err(StorageIoError::ExecutionTimeout)));
            } else {
                assert_eq!(io.await.unwrap(), 42);
            }
        }
    });
}

#[test]
fn queued_storage_timeout_and_cancelled_scan_skip_work() {
    let ran = Arc::new(AtomicBool::new(false));
    single_blocking_worker().block_on(async {
        let (release, worker) = occupy_worker().await;
        let scan_ran = ran.clone();
        let input: Arc<str> = Arc::from("pending");
        let queued_input = Arc::downgrade(&input);
        let mut scan = Box::pin(run_blocking_scan(move || {
            drop(input);
            scan_ran.store(true, Ordering::Release);
            Ok(())
        }));
        assert!(futures::poll!(&mut scan).is_pending());
        assert!(queued_input.upgrade().is_some());
        drop(scan);
        assert!(queued_input.upgrade().is_none());
        let io_ran = ran.clone();
        let result = run_storage_io(Duration::from_millis(50), StorageIoOperation::SpillWrite, move || {
            io_ran.store(true, Ordering::Release);
            Ok(())
        })
        .await;
        assert!(matches!(result, Err(StorageIoError::ExecutionTimeout)));
        // The worker cannot dequeue either aborted job yet.
        assert_eq!(Arc::strong_count(&ran), 1);
        release.send(()).unwrap();
        worker.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
    });
    assert!(!ran.load(Ordering::Acquire));
}

#[test]
fn queued_spill_releases_reservations_before_the_worker_is_available() {
    use crate::request_body::budget::{StorageBudget, TEST_BUDGET};
    use metrics_exporter_prometheus::PrometheusBuilder;
    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    // This single-threaded runtime drops both unclaimed jobs on the caller.
    let _recorder = metrics::set_default_local_recorder(&recorder);
    let budget = StorageBudget::new(16, 16, 1, 1);
    single_blocking_worker().block_on(TEST_BUDGET.scope(Arc::clone(&budget), async {
        let (release, worker) = occupy_worker().await;
        for cancel in [false, true] {
            let (mut storage, view) = BodyStorage::with_storage_timeout(1, 16, Duration::from_millis(50));
            let data = Bytes::from_static(b"ab");
            let mut write = Box::pin(storage.write(&data));
            assert!(futures::poll!(&mut write).is_pending());
            assert_eq!(budget.usage(), [2, 2, 1, 1]);
            assert!(handle
                .render()
                .lines()
                .any(|line| line == "edgion_request_body_storage_io_inflight 1"));
            if cancel {
                drop(write);
            } else {
                assert!(write.await.is_err());
            }
            drop(storage);
            drop(view);
            assert_eq!(budget.usage(), [0; 4]);
            let rendered = handle.render();
            assert!(rendered
                .lines()
                .any(|line| line == "edgion_request_body_storage_io_inflight 0"));
            // Timeout counts once. Dropping the next waiter adds no failure.
            let mut failures = rendered
                .lines()
                .filter(|line| line.starts_with("edgion_request_body_storage_io_failures_total{"));
            let sample = failures.next().expect("one storage timeout");
            assert!(sample.contains("operation=\"spill_create\"") && sample.contains("reason=\"execution_timeout\""));
            assert!(sample.ends_with(" 1"));
            assert!(failures.next().is_none());
        }
        release.send(()).unwrap();
        worker.await.unwrap();
    }));
}

#[tokio::test]
async fn budget_is_retained_by_late_append_after_timeout_or_cancellation() {
    use crate::request_body::budget::{StorageBudget, TEST_BUDGET};
    for cancel in [false, true] {
        let budget = StorageBudget::new(16, 16, 1, 1);
        let (mut storage, view) = TEST_BUDGET
            .scope(Arc::clone(&budget), async {
                let (mut storage, view) = BodyStorage::with_storage_timeout(1, 16, Duration::from_millis(100));
                storage.write(&Bytes::from_static(b"ab")).await.unwrap();
                (storage, view)
            })
            .await;
        let gate = blocking_hook(StorageIoOperation::SpillWrite);
        let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
            let result = storage.write(&Bytes::from_static(b"cd")).await;
            (storage, result)
        }));
        wait_until_entered(gate.entered).await;
        assert_eq!(budget.usage(), [2, 4, 1, 1]);
        if cancel {
            task.abort();
            assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        } else {
            let (storage, result) = task.await.unwrap();
            assert!(result.is_err());
            drop(storage);
        }
        drop(view);
        assert_eq!(budget.usage(), [2, 4, 1, 1]);
        gate.release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while budget.usage() != [0; 4] {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn partially_written_file_keeps_attempted_disk_reservation_until_last_owner() {
    use crate::request_body::budget::StorageBudget;
    let budget = StorageBudget::new(16, 16, 1, 1);
    let lease = budget.capture().unwrap();
    let file = Arc::new(BudgetedFile {
        file: tempfile().unwrap(),
        disk: budget.disk.reserve(0).unwrap().shared(),
        _file_slot: budget.files.reserve(1).unwrap(),
        lease,
    });
    let retained = Arc::clone(&file);
    file.disk.grow(8).unwrap();
    let result: Result<(), StorageIoError> =
        run_storage_io(Duration::from_secs(1), StorageIoOperation::SpillWrite, move || {
            write_all_at(&file, b"part", 0)?;
            Err(io::Error::other("injected failure after a partial append"))
        })
        .await;
    assert!(result.is_err());
    assert_eq!(retained.metadata().unwrap().len(), 4);
    assert_eq!(budget.usage(), [0, 8, 1, 1]);
    drop(retained);
    assert_eq!(budget.usage(), [0; 4]);
}

struct OpaqueInput {
    bytes: Vec<u8>,
    dropped: Arc<AtomicBool>,
}
impl AsRef<[u8]> for OpaqueInput {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
impl Drop for OpaqueInput {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}
fn opaque_input(bytes: &[u8]) -> (Bytes, Arc<AtomicBool>) {
    let dropped = Arc::new(AtomicBool::new(false));
    let body = Bytes::from_owner(OpaqueInput {
        bytes: bytes.to_vec(),
        dropped: Arc::clone(&dropped),
    });
    (body, dropped)
}

#[test]
fn mutation_releases_opaque_inputs_before_waiting_for_scanner_or_io() {
    single_blocking_worker().block_on(async {
        use crate::request_body::budget::{StorageBudget, TEST_BUDGET};
        let budget = StorageBudget::new(32, 32, 1, 1);
        TEST_BUDGET
            .scope(Arc::clone(&budget), async {
                let (mut storage, view) = BodyStorage::with_limits(1, 32);
                storage.write(&Bytes::from_static(b"abcdef")).await.unwrap();
                storage.finish().await.unwrap();
                let (release, worker) = occupy_worker().await;
                let (from, from_dropped) = opaque_input(b"--ab--");
                let (to, to_dropped) = opaque_input(b"--xy--");
                let mut mutation = Box::pin(view.replace_literal(from.slice(2..4), to.slice(2..4), 32));
                drop(from);
                drop(to);
                assert!(futures::poll!(&mut mutation).is_pending());
                assert!(from_dropped.load(Ordering::Acquire));
                assert!(to_dropped.load(Ordering::Acquire));
                assert_eq!(budget.usage()[0], 2);
                drop(mutation);
                release.send(()).unwrap();
                worker.await.unwrap();
                assert_eq!(budget.usage()[0], 0);

                let (original, replacement_dropped) = opaque_input(b"--xy--");
                let replacement = original.slice(2..4);
                drop(original);
                let gate = blocking_hook(StorageIoOperation::MaterializeRead);
                let work_view = Arc::clone(&view);
                let task = tokio::spawn(STORAGE_IO_TEST_HOOK.scope(gate.hook, async move {
                    work_view.replace_slice(0..2, replacement).await
                }));
                wait_until_entered(gate.entered).await;
                assert!(replacement_dropped.load(Ordering::Acquire));
                assert_eq!(budget.usage()[0], 8);
                gate.release.send(()).unwrap();
                assert_eq!(task.await.unwrap().unwrap(), "xycdef");
                drop(view);
                drop(storage);
            })
            .await;
        assert_eq!(budget.usage(), [0; 4]);
    });
}
