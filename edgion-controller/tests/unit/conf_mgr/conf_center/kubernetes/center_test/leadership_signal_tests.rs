use super::*;
use crate::conf_mgr::conf_center::traits::LeadershipStatus;

#[tokio::test(start_paused = true)]
async fn required_exit_retires_publication_before_sibling_drain_in_both_modes() {
    use crate::conf_mgr::conf_center::kubernetes::controller::supervise_children;
    use crate::conf_mgr::sync_runtime::resource_processor::{handlers::HttpRouteHandler, ResourceProcessor};
    use crate::conf_sync::conf_server::{ConfigSyncGrpcServer, ConfigSyncServerProvider};
    use edgion_common::conf_sync::proto::{config_sync_server::ConfigSync, ServerInfoRequest};

    struct Provider(Arc<KubernetesCenter>);
    impl ConfigSyncServerProvider for Provider {
        fn config_sync_server(&self) -> Option<Arc<ConfigSyncServer>> {
            self.0.config_sync_server()
        }
    }

    for mode in [HaMode::LeaderOnly, HaMode::AllServe] {
        for served_seconds in [None, Some(299), Some(300)] {
            let mut center = unconnected_center();
            center.config.ha_mode = mode;
            let center = Arc::new(center);
            let rpc = ConfigSyncGrpcServer::new(Arc::new(Provider(center.clone())), CancellationToken::new());
            let info = || rpc.get_server_info(tonic::Request::new(ServerInfoRequest::default()));
            let watchers = center.begin_resource_epoch();
            let processor = Arc::new(ResourceProcessor::new(
                "HTTPRoute",
                10,
                Arc::new(HttpRouteHandler::default()),
                center.runtime.clone(),
            ));
            center.runtime.processor_registry.register(processor.clone());
            processor.on_init_done();
            let server = Arc::new(ConfigSyncServer::new());
            let (tx, mut events) = mpsc::channel(1);
            KubernetesCenter::run_caches_ready(
                server.clone(),
                center.runtime.clone(),
                vec!["HTTPRoute"],
                vec![],
                tx,
                watchers.cancel_token(),
                watch::channel(true).1,
            )
            .await;
            if let Some(seconds) = served_seconds {
                assert!(matches!(events.recv().await, Some(LifecycleEvent::CachesReady)));
                assert!(center.publish_epoch(server.clone(), &watchers, || {}));
                assert!(center.runtime.processor_registry.is_registration_complete());
                assert!(center.is_ready());
                assert!(info().await.is_ok());
                tokio::time::advance(Duration::from_secs(seconds)).await;
            }

            let mut children = JoinSet::new();
            let (release, held) = tokio::sync::oneshot::channel();
            children.spawn(async move {
                held.await?;
                Ok(())
            });
            children.spawn(async { Ok(()) });
            let child_cancel = watchers.cancel.child_token();
            let cleanup_started = child_cancel.clone();
            let shutdown = ShutdownHandle::new();
            let epoch = watchers.epoch.clone();
            let supervisor = tokio::spawn(async move {
                supervise_children(&epoch, children, &child_cancel, &mut shutdown.signal()).await
            });
            cleanup_started.cancelled().await;
            assert!(!watchers.cancel.is_cancelled(), "task failure must not signal demotion");
            assert!(!center.is_ready());
            assert_eq!(info().await.unwrap_err().code(), tonic::Code::Unavailable);
            if served_seconds.is_none() {
                assert!(matches!(events.recv().await, Some(LifecycleEvent::CachesReady)));
                assert!(!center.publish_epoch(server, &watchers, || panic!("late ready action")));
                assert!(!center.runtime.processor_registry.is_registration_complete());
            }
            assert!(!watchers.epoch.while_serving(|| panic!("late promotion action")));
            tokio::time::advance(Duration::from_secs(2)).await;
            assert!(!supervisor.is_finished());
            release.send(()).unwrap();
            assert!(matches!(
                supervisor.await.unwrap(),
                ControllerExitReason::AllControllersStopped
            ));
            assert_eq!(watchers.epoch.retire(), served_seconds == Some(300));
            center.stop_resource_epoch(watchers).await;
            assert!(center.publish_epoch(Arc::default(), &center.begin_resource_epoch(), || {}));
            assert!(info().await.is_ok());
        }
    }
}

/// Build a `KubernetesCenter` without touching a cluster. Only the
/// leadership signal is exercised, which never talks to the apiserver.
pub(super) fn unconnected_center() -> KubernetesCenter {
    let config = KubernetesConfig::default();
    let runtime = Arc::new(ControllerRuntime::new());
    runtime.set_single_publisher(config.ha_mode() != HaMode::AllServe);
    KubernetesCenter {
        controller_name: "edgion.io/gateway-controller".into(),
        config,
        writer: KubernetesStorage::new_unconnected_for_test(),
        epoch: RwLock::default(),
        term_token_slot: Arc::new(ArcSwap::from_pointee(CancellationToken::new())),
        shutdown_handle: Mutex::new(None),
        runtime,
        leader_flag: Arc::new(watch::channel(false).0),
    }
}

#[tokio::test]
async fn controller_epochs_receive_the_center_selected_reference_grant_transport() {
    use super::super::version_detection::{GatewayClassVersion, GatewayVersion, ReferenceGrantVersion};
    let center = unconnected_center();
    let selected = center.writer.selection();
    selected.set(ReferenceGrantVersion::V1Beta1).unwrap();
    let selected_class = center.writer.gateway_class_selection();
    selected_class.set(GatewayClassVersion::V1Beta1).unwrap();
    let selected_gateway = center.writer.gateway_selection();
    selected_gateway.set(GatewayVersion::V1Beta1).unwrap();
    let client = Client::new(
        tower::service_fn(|_request: http::Request<kube::client::Body>| async {
            Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::empty()))
        }),
        "default",
    );
    for _ in 0..2 {
        let version = selected.get().copied();
        let controller = center
            .create_k8s_controller(
                &client,
                version,
                selected_class.get().copied(),
                selected_gateway.get().copied(),
                None,
                HashMap::new(),
            )
            .unwrap();
        assert_eq!(controller.reference_grant_version, Some(ReferenceGrantVersion::V1Beta1));
        assert_eq!(controller.gateway_class_version, Some(GatewayClassVersion::V1Beta1));
        assert_eq!(controller.gateway_version, Some(GatewayVersion::V1Beta1));
    }
    assert_eq!(
        center.writer.selected_reference_grant_version().await.unwrap(),
        ReferenceGrantVersion::V1Beta1
    );
    assert_eq!(
        center.writer.selected_gateway_class_version().await.unwrap(),
        GatewayClassVersion::V1Beta1
    );
    assert_eq!(
        center.writer.selected_gateway_version().await.unwrap(),
        GatewayVersion::V1Beta1
    );
}

#[tokio::test]
async fn epoch_stop_withdraws_publication_before_blocked_descendant_drain() {
    let center = unconnected_center();
    let watchers = center.begin_resource_epoch();
    let server = Arc::new(ConfigSyncServer::new());
    assert!(center.publish_epoch(server.clone(), &watchers, || {}));
    let slot = center
        .term_token_slot()
        .expect("leader-only streams follow the serving epoch");
    let old_term = slot.load_full();
    assert!(Arc::ptr_eq(&center.config_sync_server().unwrap(), &server));
    watchers.cancel.cancel();
    assert!(old_term.is_cancelled());
    assert!(
        center.config_sync_server().is_none(),
        "demotion must reject new probes before cleanup"
    );
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
    watchers.tracker.spawn(async move {
        let _ = finish_rx.await;
    });
    let cleanup = center.stop_resource_epoch(watchers);
    futures::pin_mut!(cleanup);
    assert!(futures::poll!(&mut cleanup).is_pending());
    assert!(center.config_sync_server().is_none());
    finish_tx.send(()).unwrap();
    cleanup.await;

    let next_server = Arc::new(ConfigSyncServer::new());
    assert!(center.publish_epoch(next_server.clone(), &center.begin_resource_epoch(), || {}));
    assert!(old_term.is_cancelled());
    assert!(!slot.load().is_cancelled());
    assert!(Arc::ptr_eq(&center.config_sync_server().unwrap(), &next_server));
}

#[tokio::test]
async fn all_serve_replica_keeps_its_provider_across_lease_loss() {
    let mut center = unconnected_center();
    center.config.ha_mode = HaMode::AllServe;
    assert!(center.term_token_slot().is_none());
    let server = Arc::new(ConfigSyncServer::new());
    center.leader_flag.send_replace(true);
    assert!(center.publish_epoch(server.clone(), &center.begin_resource_epoch(), || {}));
    center.leader_flag.send_replace(false);
    assert!(Arc::ptr_eq(&center.config_sync_server().unwrap(), &server));
}

/// The two leadership signals deliberately DISAGREE in Kubernetes mode.
///
/// `leadership_status()` must stay `NotApplicable` — it drives the Admin API
/// not-leader 409 gate, and Kubernetes routes admin traffic to the leader
/// via the `edgion.io/leader` pod-label Service selector while `all-serve`
/// followers must keep serving reads. `leader_signal()` must nevertheless be
/// `Some`, because the federation client is a process-wide singleton keyed
/// by a replica-invariant `controller_id`.
///
/// "Unifying" the two would either 409 every follower request or let every
/// replica fight over the federation session. This test exists to make that
/// mistake fail loudly.
#[tokio::test]
async fn leadership_status_is_not_applicable_while_leader_signal_is_some() {
    let center = unconnected_center();
    assert_eq!(
        center.leadership_status(),
        LeadershipStatus::NotApplicable,
        "K8s must keep the Admin API not-leader gate disabled"
    );
    assert!(
        center.leader_signal().is_some(),
        "K8s must still expose a live leadership signal for the federation client"
    );
}

/// The signal exists from `new()` onward and tracks the shared sender, so
/// the federation supervisor can never subscribe before the signal exists.
#[tokio::test]
async fn leader_signal_tracks_the_shared_flag() {
    let center = unconnected_center();
    let mut rx = center.leader_signal().expect("signal present at construction");
    assert!(!*rx.borrow_and_update(), "a fresh center starts as a follower");

    center.leader_flag.send_replace(true);
    assert!(*rx.borrow(), "promotion must be visible to subscribers");
}
