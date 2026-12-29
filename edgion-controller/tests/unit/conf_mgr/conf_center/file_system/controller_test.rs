use super::*;
use crate::conf_mgr::conf_center::file_system::{storage::build_resource_path_from_key, FileSystemEvent};
use crate::conf_mgr::conf_center::non_kube_common::CenterBase;
use crate::conf_mgr::sync_runtime::{HandlerContext, ProcessorHandler, ShutdownHandle};
use edgion_resources::{GatewayClass, GatewayClassStatus, SupportedFeature};
use std::cell::Cell;
use tokio::sync::{mpsc, oneshot, Notify};

#[derive(Default)]
struct BeforeStatusIo {
    entered: Notify,
    resume: Notify,
}

struct ClassHandler {
    feature: &'static str,
    gate: Option<Arc<BeforeStatusIo>>,
}

impl ClassHandler {
    async fn before_status_io(&self) {
        if let Some(gate) = &self.gate {
            gate.entered.notify_one();
            gate.resume.notified().await;
        }
    }
}

#[async_trait]
impl ProcessorHandler<GatewayClass> for ClassHandler {
    fn update_status(&self, obj: &mut GatewayClass, _: &HandlerContext, _: &[String]) {
        obj.status = Some(GatewayClassStatus {
            supported_features: Some(vec![SupportedFeature {
                name: self.feature.into(),
            }]),
            ..Default::default()
        });
    }

    async fn after_publish(&self, _: &GatewayClass, _: &HandlerContext) {
        self.before_status_io().await;
    }

    async fn after_unpublish(&self, _: &GatewayClass, _: &HandlerContext) {
        self.before_status_io().await;
    }
}

#[derive(Clone, Copy)]
enum Mutation {
    Write,
    Delete,
}

#[test]
fn filesystem_rebuild_drains_submitted_status_write() {
    check_worker_recovery(Mutation::Write);
}

#[test]
fn filesystem_rebuild_drains_submitted_status_delete() {
    check_worker_recovery(Mutation::Delete);
}

fn check_worker_recovery(mutation: Mutation) {
    let _guard = crate::services::credential_manager::lock_test_service();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build().unwrap()
        .block_on(async {
            let base = CenterBase::default();
            let shutdown = ShutdownHandle::new();
            let directory = tempfile::tempdir().unwrap();
            let kind = "GatewayClass";
            let path = build_resource_path_from_key(directory.path(), kind, "edge");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let sidecar = FileSystemStatusHandler::status_path(&path);
            std::fs::write(&sidecar, "{}").unwrap();
            let content = "apiVersion: gateway.networking.k8s.io/v1\nkind: GatewayClass\nmetadata: {name: edge}\nspec: {controllerName: example.com/test}";
            let read_status = || edgion_resources::yaml::from_slice::<serde_json::Value>(&std::fs::read(&sidecar).unwrap()).unwrap();
            let gate = Arc::new(BeforeStatusIo::default());
            let first = Cell::new(true);
            let (started, mut generations) = mpsc::unbounded_channel();
            let lifecycle = base.run_lifecycle(shutdown.clone(), "fs-test", |signal, runtime, failure, scope| {
                let old = first.replace(false);
                let registry = Arc::new(PathRegistry::default());
                let backend = FileSystemControllerBackend {
                    scope: scope.clone(),
                    watcher: Arc::new(FileSystemWatcher::new(directory.path().into(), registry.clone(), None)),
                    registry,
                };
                let handler = ClassHandler {
                    feature: if old { "HTTPRoute" } else { "Gateway" },
                    gate: old.then(|| gate.clone()),
                };
                let processor = Arc::new(ResourceProcessor::new(kind, 8, Arc::new(handler), runtime.clone()));
                runtime.processor_registry.register(processor.clone());
                if old && matches!(mutation, Mutation::Delete) {
                    processor.save(edgion_resources::yaml::from_str(content).unwrap());
                }
                let (events, rx) = mpsc::channel(4);
                let controller = backend.launch(kind, processor, rx, signal);
                runtime.processor_registry.mark_registration_complete();
                started.send((events, failure, scope)).unwrap();
                tokio::spawn(async move { let _ = controller.await; })
            });
            let driver = async {
                let (events, failure, scope) = generations.recv().await.unwrap();
                events.send(FileSystemEvent::InitDone).await.unwrap();
                while !base.is_ready() {
                    tokio::task::yield_now().await;
                }
                let event = match mutation {
                    Mutation::Write => {
                        std::fs::write(&path, content).unwrap();
                        FileSystemEvent::Apply { path: path.clone(), content: content.into() }
                    }
                    Mutation::Delete => FileSystemEvent::Delete("__DELETE__:GatewayClass:edge".into()),
                };
                events.send(event).await.unwrap();
                gate.entered.notified().await;

                // The real worker has finished any spec and sidecar reads. Occupy the only
                // blocking thread before letting it submit the physical write or removal.
                let (release_disk, blocked) = std::sync::mpsc::channel::<()>();
                let (entered, running) = oneshot::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    entered.send(()).unwrap();
                    let _ = blocked.recv();
                });
                running.await.unwrap();
                let before_io = scope.tracker.len();
                gate.resume.notify_one();
                tokio::time::timeout(Duration::from_secs(3), async {
                    while scope.tracker.len() == before_io {
                        tokio::task::yield_now().await;
                    }
                }).await.expect("the worker must submit its status mutation to the retiring generation");
                assert_eq!(scope.tracker.len(), before_io + 1);
                failure.send("sibling failed".into()).unwrap();
                while !scope.tracker.is_closed() || scope.tracker.len() != 1 {
                    tokio::task::yield_now().await;
                }
                assert!(!base.is_ready());
                assert!(base.runtime().processor_registry.is_registration_complete(),
                    "the generation must not reset while its disk mutation is blocked");
                assert_eq!(read_status(), serde_json::json!({}));
                release_disk.send(()).unwrap();
                blocker.await.unwrap();

                let (next_events, _failure, _) = generations.recv().await.unwrap();
                match mutation {
                    Mutation::Write => assert_eq!(read_status()["supportedFeatures"][0]["name"], "HTTPRoute"),
                    Mutation::Delete => assert!(!sidecar.exists()),
                }
                std::fs::write(&path, content).unwrap();
                next_events.send(FileSystemEvent::InitApply { path: path.clone(), content: content.into() }).await.unwrap();
                next_events.send(FileSystemEvent::InitDone).await.unwrap();
                while !base.is_ready() {
                    tokio::task::yield_now().await;
                }
                assert_eq!(read_status()["supportedFeatures"][0]["name"], "Gateway");
                shutdown.shutdown();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async { tokio::join!(lifecycle, driver) })
                .await.expect("filesystem recovery did not complete");
            result.unwrap();
        });
}
