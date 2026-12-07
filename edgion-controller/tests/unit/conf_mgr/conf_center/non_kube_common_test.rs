use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use crate::conf_mgr::sync_runtime::ShutdownHandle;

use super::CenterBase;

#[tokio::test]
async fn required_kind_exit_interrupts_a_blocked_initialization_phase() {
    for panic_in_kind in [false, true] {
        let mut kinds = super::RequiredControllers::default();
        let (finish, release) = tokio::sync::oneshot::channel();
        let child = tokio::spawn(async move {
            release.await.unwrap();
            assert!(!panic_in_kind, "synthetic kind panic");
            Ok(())
        });
        kinds.insert("HTTPRoute", child);
        let phase = kinds.during(std::future::pending::<()>());
        tokio::pin!(phase);
        assert!(futures::poll!(&mut phase).is_pending());
        finish.send(()).unwrap();
        let error = tokio::time::timeout(Duration::from_secs(1), phase)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), "Required HTTPRoute controller stopped unexpectedly");
    }
}

#[test]
fn idle_filesystem_controller_recovers_after_its_worker_panics() {
    use crate::conf_mgr::conf_center::file_system::{FileSystemEvent, FileSystemResourceController, PathRegistry};
    use crate::conf_mgr::ControllerRuntime;
    use edgion_resources::HTTPRoute;

    struct PanicOnMissing;
    #[async_trait::async_trait]
    impl super::ProcessorHandler<HTTPRoute> for PanicOnMissing {
        fn synthetic_object(&self, _: &str, _: &ControllerRuntime) -> Option<HTTPRoute> {
            panic!("synthetic worker panic");
        }
    }

    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            let base = CenterBase::default();
            let shutdown = ShutdownHandle::new();
            let generations = Cell::new(0);
            let ingress = RefCell::new(None);
            let (observed, mut observation) = tokio::sync::mpsc::unbounded_channel();
            let directory = tempfile::tempdir().unwrap();
            let lifecycle = base.run_lifecycle(shutdown.clone(), "fs-test", |signal, runtime, failure, scope| {
                generations.set(generations.get() + 1);
                assert_generation_withdrawn(&base);
                let processor = Arc::new(super::ResourceProcessor::<HTTPRoute>::new(
                    "HTTPRoute",
                    10,
                    Arc::new(PanicOnMissing),
                    runtime.clone(),
                ));
                runtime.processor_registry.register(processor.clone());
                let (tx, rx) = tokio::sync::mpsc::channel(4);
                let ctrl = FileSystemResourceController::new(
                    "HTTPRoute",
                    processor,
                    directory.path().to_owned(),
                    Arc::new(PathRegistry::default()),
                    rx,
                )
                .with_shutdown(signal);
                let mut kinds = super::RequiredControllers::default();
                kinds.insert("HTTPRoute", scope.spawn(ctrl.run()));
                tx.try_send(FileSystemEvent::InitDone).unwrap();
                *ingress.borrow_mut() = Some(tx);
                runtime.processor_registry.mark_registration_complete();
                let observed = observed.clone();
                tokio::spawn(async move {
                    let error = kinds.during(std::future::pending::<()>()).await.unwrap_err();
                    let _ = observed.send(format!("{error:#}"));
                    let _ = failure.send(error.to_string());
                })
            });
            let driver = async {
                while !base.is_ready() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let old_server = base.config_sync_server().unwrap();
                let first = ingress.borrow().as_ref().unwrap().clone();
                first
                    .send(FileSystemEvent::Delete("__DELETE__:HTTPRoute:default/example".into()))
                    .await
                    .unwrap();
                // Keep the channel open and send nothing else. A missing or
                // unsupervised worker cannot make this generation recover.
                assert_eq!(
                    observation.recv().await.unwrap(),
                    "Required HTTPRoute controller failed: Required HTTPRoute worker stopped unexpectedly"
                );
                while generations.get() == 1 || !base.is_ready() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                assert_eq!(generations.get(), 2);
                assert!(!Arc::ptr_eq(&old_server, &base.config_sync_server().unwrap()));
                shutdown.shutdown();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(lifecycle, driver) })
                .await
                .unwrap();
            result.unwrap();
            assert_generation_withdrawn(&base);
        });
}

#[test]
fn local_controller_phase_definitions_put_config_data_before_gateway() {
    let mut providers = Vec::new();
    macro_rules! collect_provider {
        ($K:ty, $handler:expr) => {
            providers.push(stringify!($K));
        };
    }
    for_each_provider_core_resource!(collect_provider, "edgion.io/gateway-controller");
    providers.push("EndpointSlice");

    let mut dependents = Vec::new();
    macro_rules! collect_dependent {
        ($K:ty, $handler:expr) => {
            dependents.push(stringify!($K));
        };
    }
    for_each_dependent_resource!(collect_dependent, "edgion.io/gateway-controller");

    assert!(providers.contains(&"EdgionConfigData"));
    assert!(!providers.contains(&"Gateway"));
    assert!(!dependents.contains(&"EdgionConfigData"));
    assert!(!dependents.contains(&"Gateway"));
}

struct LifecycleHandler;

#[async_trait::async_trait]
impl super::ProcessorHandler<edgion_resources::HTTPRoute> for LifecycleHandler {}

fn register_ready_processor(runtime: &Arc<crate::conf_mgr::ControllerRuntime>) {
    let processor = Arc::new(super::ResourceProcessor::<edgion_resources::HTTPRoute>::new(
        "HTTPRoute",
        10,
        Arc::new(LifecycleHandler),
        runtime.clone(),
    ));
    runtime.processor_registry.register(processor.clone());
    processor.on_init_done();
    runtime.processor_registry.mark_registration_complete();
}

fn assert_generation_withdrawn(base: &CenterBase) {
    assert!(!base.is_ready());
    assert!(base.config_sync_server().is_none());
    assert!(base.controller_handle.lock().is_none());
    assert!(!base.runtime.processor_registry.is_registration_complete());
}

#[test]
fn filesystem_none_leadership_runs_immediately() {
    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let base = CenterBase::default();
            let generations = Cell::new(0);
            let sd = ShutdownHandle::new();
            let lifecycle =
                base.run_lifecycle_gated(sd.clone(), "test", None, |mut shutdown, runtime, error_tx, _scope| {
                    generations.set(generations.get() + 1);
                    register_ready_processor(&runtime);
                    tokio::spawn(async move {
                        let _error_tx = error_tx;
                        shutdown.wait().await;
                    })
                });
            tokio::pin!(lifecycle);
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert_eq!(generations.get(), 1, "None leadership must not gate");
            assert!(base.is_ready());
            sd.shutdown();
            lifecycle.await.unwrap();
            assert_generation_withdrawn(&base);
        });
}

#[test]
fn backend_completion_withdraws_ready_generation_and_shutdown_interrupts_backoff() {
    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            // Both a closed channel and an explicitly reported failure withdraw
            // the old generation before the first retry delay.
            // When orderly shutdown is already requested, closure remains normal shutdown.
            for (reported_error, orderly_shutdown) in [(false, false), (true, false), (false, true)] {
                let base = CenterBase::default();
                let sd = ShutdownHandle::new();
                let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
                let (finished_tx, finished_rx) = tokio::sync::oneshot::channel::<()>();
                let controls = RefCell::new(Some((finish_rx, finished_tx)));
                let iteration = RefCell::new(None);
                let lifecycle =
                    base.run_lifecycle_gated(sd.clone(), "test", None, |shutdown, runtime, error_tx, _scope| {
                        *iteration.borrow_mut() = Some(shutdown);
                        register_ready_processor(&runtime);
                        let (finish_rx, finished_tx) = controls.borrow_mut().take().unwrap();
                        tokio::spawn(async move {
                            finish_rx.await.unwrap();
                            if reported_error {
                                error_tx.send("synthetic backend failure".to_string()).unwrap();
                            } else {
                                drop(error_tx);
                            }
                            finished_tx.send(()).unwrap();
                        })
                    });
                tokio::pin!(lifecycle);
                assert!(futures::poll!(&mut lifecycle).is_pending());
                assert!(base.is_ready());
                assert!(base.config_sync_server().is_some());
                if orderly_shutdown {
                    sd.shutdown();
                }
                finish_tx.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(2), finished_rx)
                    .await
                    .unwrap()
                    .unwrap();
                if orderly_shutdown {
                    lifecycle.await.unwrap();
                } else {
                    assert!(futures::poll!(&mut lifecycle).is_pending());
                    assert!(!sd.is_shutdown());
                    assert_generation_withdrawn(&base);
                    sd.shutdown();
                    lifecycle.await.unwrap();
                }
                assert_generation_withdrawn(&base);
                assert!(iteration.borrow().as_ref().unwrap().is_shutdown());
            }
        });
}

#[test]
fn ready_generation_recovers_and_failed_rebuilds_share_its_budget() {
    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            let base = CenterBase::default();
            let shutdown = ShutdownHandle::new();
            let generations = Cell::new(0);
            let previous_scope = RefCell::<Option<super::LocalTaskScope>>::new(None);
            let lifecycle = base.run_lifecycle_gated(shutdown.clone(), "test", None, |_, runtime, error_tx, scope| {
                let generation = generations.get() + 1;
                generations.set(generation);
                if let Some(old) = previous_scope.borrow_mut().replace(scope.clone()) {
                    assert!(old.cancel.is_cancelled() && old.tracker.is_empty());
                    assert_generation_withdrawn(&base);
                }
                let cancel = scope.cancel.clone();
                scope.tracker.spawn(async move { cancel.cancelled().await });
                if generation <= 2 {
                    register_ready_processor(&runtime);
                }
                tokio::spawn(async move {
                    error_tx.send("synthetic failure".to_owned()).unwrap();
                })
            });
            tokio::pin!(lifecycle);
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert!(base.is_ready());
            let original_css = base.config_sync_server().unwrap();
            tokio::task::yield_now().await;
            let old = previous_scope.borrow().as_ref().unwrap().clone();
            tokio::select! {
                result = &mut lifecycle => panic!("generation terminated before backoff: {result:?}"),
                result = tokio::time::timeout(Duration::from_secs(1), old.tracker.wait()) => result.unwrap(),
            }
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert_generation_withdrawn(&base);
            assert_eq!(generations.get(), 1);
            tokio::time::advance(Duration::from_secs(2)).await;
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert_eq!(generations.get(), 2);
            assert!(base.is_ready());
            assert!(!Arc::ptr_eq(&original_css, &base.config_sync_server().unwrap()));
            // All later generations fail before readiness. A brief recovery
            // cannot replenish the budget, nor can an init failure bypass it.
            let error = tokio::time::timeout(Duration::from_secs(1000), lifecycle)
                .await
                .expect("successive failed rebuilds must exhaust the budget")
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("configuration service recovery budget exhausted"));
            assert_eq!(generations.get(), 11);
            assert!(!shutdown.is_shutdown());
            assert_generation_withdrawn(&base);
        });
}

#[test]
fn leadership_turnover_interrupts_recovery_backoff() {
    use crate::conf_mgr::conf_center::etcd::leadership_gate::{LeaderHandle, LeaderState};

    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(async {
            let base = CenterBase::default();
            let shutdown = ShutdownHandle::new();
            let leader = LeaderState::new(Duration::from_secs(30));
            leader.set_leader(true);
            let generations = Cell::new(0);
            let lifecycle = base.run_lifecycle_gated(
                shutdown.clone(),
                "test",
                Some(LeaderHandle::from_state(leader.clone())),
                |mut signal, runtime, error_tx, _| {
                    generations.set(generations.get() + 1);
                    let fail = generations.get() == 1;
                    register_ready_processor(&runtime);
                    tokio::spawn(async move {
                        if fail {
                            error_tx.send("synthetic failure".to_owned()).unwrap();
                        } else {
                            let _error_tx = error_tx;
                            signal.wait().await;
                        }
                    })
                },
            );
            tokio::pin!(lifecycle);
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert!(base.is_ready());
            tokio::task::yield_now().await;
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert_generation_withdrawn(&base);
            leader.set_leader(false);
            assert!(futures::poll!(&mut lifecycle).is_pending());
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert_eq!(generations.get(), 1);
            leader.set_leader(true);
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert_eq!(
                generations.get(),
                2,
                "regained leadership should bypass the old term's delay"
            );
            shutdown.shutdown();
            lifecycle.await.unwrap();
        });
}

#[test]
fn term_turnover_during_failed_startup_drain_returns_to_election_gate() {
    use crate::conf_mgr::conf_center::etcd::leadership_gate::{LeaderHandle, LeaderState};

    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let base = CenterBase::default();
            let shutdown = ShutdownHandle::new();
            let leader = LeaderState::new(Duration::from_secs(30));
            leader.set_leader(true);
            let release = Arc::new(tokio::sync::Notify::new());
            let first_scope = RefCell::new(None);
            let generations = Cell::new(0);
            let lifecycle = base.run_lifecycle_gated(
                shutdown.clone(),
                "test",
                Some(LeaderHandle::from_state(leader.clone())),
                |mut signal, runtime, error_tx, scope| {
                    generations.set(generations.get() + 1);
                    if generations.get() == 1 {
                        *first_scope.borrow_mut() = Some(scope.clone());
                        let release = release.clone();
                        scope.tracker.spawn(async move { release.notified().await });
                        return tokio::spawn(async move { error_tx.send("cold-start failure".into()).unwrap() });
                    }
                    register_ready_processor(&runtime);
                    tokio::spawn(async move {
                        let _error_tx = error_tx;
                        signal.wait().await;
                    })
                },
            );
            tokio::pin!(lifecycle);
            assert!(futures::poll!(&mut lifecycle).is_pending());
            tokio::task::yield_now().await;
            assert!(futures::poll!(&mut lifecycle).is_pending());
            let old = first_scope.borrow_mut().take().unwrap();
            assert!(old.cancel.is_cancelled());
            leader.set_leader(false);
            leader.set_leader(true);
            release.notify_one();
            tokio::task::yield_now().await;
            // Even when the final leader flag is true, the failed first
            // attempt belongs to the retired term and cannot end the process.
            assert!(futures::poll!(&mut lifecycle).is_pending());
            assert!(old.tracker.is_empty());
            assert_eq!(generations.get(), 2);
            assert!(base.is_ready());
            shutdown.shutdown();
            lifecycle.await.unwrap();
        });
}

#[test]
fn shutdown_or_initialization_failure_drains_descendants_before_reset() {
    use crate::conf_mgr::conf_center::etcd::leadership_gate::{LeaderHandle, LeaderState};
    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for (initialize, backend_failure, leadership_transition) in [
                (false, false, false),
                (true, false, false),
                (false, true, false),
                (true, false, true),
            ] {
                let base = CenterBase::default();
                let shutdown = ShutdownHandle::new();
                let leader = LeaderState::new(Duration::from_secs(30));
                leader.set_leader(true);
                let started = Arc::new(tokio::sync::Notify::new());
                let draining = Arc::new(tokio::sync::Notify::new());
                let release = Arc::new(tokio::sync::Semaphore::new(0));
                let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let generations = Cell::new(0);
                let lifecycle = base.run_lifecycle_gated(
                    shutdown.clone(),
                    "drain-test",
                    leadership_transition.then(|| LeaderHandle::from_state(leader.clone())),
                    |mut signal, runtime, error_tx, scope| {
                        generations.set(generations.get() + 1);
                        register_ready_processor(&runtime);
                        if !initialize {
                            // Leave an incomplete registration to exercise the
                            // initialization wait rather than the serving wait.
                            runtime.processor_registry.clear_processors();
                        }
                        let started = started.clone();
                        let draining = draining.clone();
                        let release = release.clone();
                        let dropped = dropped.clone();
                        let cancel = scope.cancel.clone();
                        // Deliberately delay one descendant's completion after
                        // cancellation. The center must wait, not merely signal.
                        scope.tracker.spawn(async move {
                            cancel.cancelled().await;
                            draining.notify_one();
                            let _permit = release.acquire().await.unwrap();
                            dropped.store(true, std::sync::atomic::Ordering::Release);
                        });
                        tokio::spawn(async move {
                            started.notify_one();
                            if backend_failure {
                                error_tx.send("synthetic initialization failure".to_owned()).unwrap();
                            } else {
                                let _error_tx = error_tx;
                                signal.wait().await;
                            }
                        })
                    },
                );
                let driver = async {
                    started.notified().await;
                    if leadership_transition {
                        leader.set_leader(false);
                    } else if !backend_failure {
                        shutdown.shutdown();
                    }
                    draining.notified().await;
                    assert!(!base.is_ready(), "withdraw readiness before waiting for descendants");
                    assert_eq!(
                        base.runtime.processor_registry.is_registration_complete(),
                        initialize,
                        "reset must wait until all descendants finish"
                    );
                    assert!(!dropped.load(std::sync::atomic::Ordering::Acquire));
                    if leadership_transition {
                        // Leadership returning during drain cannot override a
                        // process shutdown and launch another generation.
                        shutdown.shutdown();
                        leader.set_leader(true);
                    }
                    release.add_permits(1);
                };
                let (result, ()) =
                    tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(lifecycle, driver) })
                        .await
                        .unwrap();
                assert_eq!(result.is_err(), backend_failure);
                assert!(dropped.load(std::sync::atomic::Ordering::Acquire));
                assert_eq!(generations.get(), 1, "shutdown cannot start a successor");
                assert_generation_withdrawn(&base);
            }
        });
}
