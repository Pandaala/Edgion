use super::*;
use crate::conf_mgr::conf_center::kubernetes::controller::supervise_children;
use crate::services::conf_sync_ca::rotation;
use std::future::Future;
use tokio::sync::oneshot;
use tokio::time::Instant;

struct Generation {
    events: mpsc::Sender<LifecycleEvent>,
    fail: oneshot::Sender<()>,
    child_cancel: CancellationToken,
    release_sibling: oneshot::Sender<()>,
    exit_reported: oneshot::Receiver<()>,
    release_descendant: oneshot::Sender<()>,
}

// Substitute only the Kubernetes sources. The real event loops retain ownership
// of publication, teardown, runtime reset, the failure budget and the next start.
fn start_generation(
    center: &KubernetesCenter,
    events: mpsc::Sender<LifecycleEvent>,
    shutdown: &ShutdownHandle,
    starts: &mpsc::UnboundedSender<Generation>,
) -> StartedWatchers {
    let mut watchers = center.begin_resource_epoch();
    let (fail, failed) = oneshot::channel();
    let (release_sibling, sibling) = oneshot::channel();
    let (exit_tx, exit_reported) = oneshot::channel();
    let (release_descendant, descendant) = oneshot::channel();
    let child_cancel = watchers.cancel.child_token();
    let epoch = watchers.epoch.clone();
    let mut children = JoinSet::new();
    children.spawn(async move {
        failed.await?;
        Ok(())
    });
    children.spawn(async move {
        sibling.await?;
        Ok(())
    });
    let mut signal = shutdown.signal();
    let cancel = child_cancel.clone();
    let tx = events.clone();
    watchers.spawn("controller", async move {
        let reason = supervise_children(&epoch, children, &cancel, &mut signal).await;
        tx.send(LifecycleEvent::ControllerExit(reason)).await.unwrap();
        exit_tx.send(()).unwrap();
    });
    watchers.tracker.spawn(async move {
        let _ = descendant.await;
    });
    assert!(starts
        .send(Generation {
            events,
            fail,
            child_cancel,
            release_sibling,
            exit_reported,
            release_descendant,
        })
        .is_ok());
    (watchers, Arc::default())
}

async fn next_generation(
    lifecycle: &mut (impl Future<Output = ()> + Unpin),
    starts: &mut mpsc::UnboundedReceiver<Generation>,
) -> Generation {
    tokio::select! {
        _ = lifecycle => panic!("lifecycle ended before its next generation"),
        started = starts.recv() => started.unwrap(),
        _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("expected a retry within ten seconds"),
    }
}

async fn exercise_recovery(mode: HaMode, served_seconds: u64, expected_retry: u64) {
    let mut center = super::leadership_signal_tests::unconnected_center();
    center.config.ha_mode = mode;
    center.runtime.set_single_publisher(mode == HaMode::LeaderOnly);
    let (start_tx, mut starts) = mpsc::unbounded_channel();
    let client = Client::new(
        tower::service_fn(|_: http::Request<kube::client::Body>| {
            std::future::pending::<Result<http::Response<kube::client::Body>, std::io::Error>>()
        }),
        "default",
    );
    let leader = LeaderElection::new(
        client.clone(),
        InternalLeaderElectionConfig {
            lease_name: "test".into(),
            lease_namespace: "default".into(),
            pod_namespace: "default".into(),
            identity: "test".into(),
            lease_duration_secs: 15,
            renew_deadline_secs: 10,
            retry_period_secs: 2,
        },
        center.leader_flag.clone(),
    )
    .handle();
    center.leader_flag.send_replace(mode == HaMode::LeaderOnly);
    let shutdown = ShutdownHandle::new();
    let launch = |tx| std::future::ready(Ok(start_generation(&center, tx, &shutdown, &start_tx)));
    let lifecycle = async {
        match mode {
            HaMode::LeaderOnly => assert!(matches!(
                center.run_main_flow(&client, &leader, &shutdown, launch).await,
                MainFlowExit::Shutdown
            )),
            HaMode::AllServe => center
                .run_all_serve_lifecycle(&client, &leader, &shutdown, launch)
                .await
                .unwrap(),
        }
    };
    tokio::pin!(lifecycle);

    // Prime the actual budget. Only a stable second generation earns another two-second retry.
    let first = next_generation(&mut lifecycle, &mut starts).await;
    first.fail.send(()).unwrap();
    first.child_cancel.cancelled().await;
    first.release_sibling.send(()).unwrap();
    first.exit_reported.await.unwrap();
    first.release_descendant.send(()).unwrap();
    let serving = next_generation(&mut lifecycle, &mut starts).await;
    serving.events.send(LifecycleEvent::CachesReady).await.unwrap();
    assert!(futures::poll!(&mut lifecycle).is_pending());
    assert!(center.config_sync_server().is_some());
    assert_eq!(rotation::is_leader(), mode == HaMode::LeaderOnly);

    tokio::time::advance(Duration::from_secs(served_seconds)).await;
    serving.fail.send(()).unwrap();
    serving.child_cancel.cancelled().await;
    assert!(center.config_sync_server().is_none());
    if mode == HaMode::AllServe {
        center.leader_flag.send_replace(true);
        serving.events.send(LifecycleEvent::LeadershipAcquired).await.unwrap();
        assert!(futures::poll!(&mut lifecycle).is_pending());
        assert_eq!(
            serving.events.capacity(),
            serving.events.max_capacity(),
            "promotion event was not consumed"
        );
        assert!(!rotation::is_leader(), "a retired generation started leader jobs");
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(futures::poll!(&mut lifecycle).is_pending());
    assert!(starts.try_recv().is_err());
    assert!(center.runtime.processor_registry.is_registration_complete());
    serving.release_sibling.send(()).unwrap();
    serving.exit_reported.await.unwrap();

    // The center now owns the exit, but cannot reset while a tracked descendant is alive.
    assert!(futures::poll!(&mut lifecycle).is_pending());
    tokio::time::advance(Duration::from_secs(8)).await;
    assert!(futures::poll!(&mut lifecycle).is_pending());
    assert!(starts.try_recv().is_err());
    assert!(center.runtime.processor_registry.is_registration_complete());
    let drained_at = Instant::now();
    serving.release_descendant.send(()).unwrap();
    let successor = next_generation(&mut lifecycle, &mut starts).await;
    assert_eq!(drained_at.elapsed(), Duration::from_secs(expected_retry));
    assert!(!center.runtime.processor_registry.is_registration_complete());

    shutdown.shutdown();
    successor.child_cancel.cancelled().await;
    successor.release_sibling.send(()).unwrap();
    successor.fail.send(()).unwrap();
    successor.exit_reported.await.unwrap();
    successor.release_descendant.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(8), lifecycle).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn recovery_loops_drain_before_reset_and_charge_only_serving_time() {
    // Both production loops manage process-global leader services.
    const CHILD: &str = "EDGION_TEST_KUBE_RECOVERY_LOOPS";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "conf_mgr::conf_center::kubernetes::center::recovery_loop_tests::recovery_loops_drain_before_reset_and_charge_only_serving_time", "--nocapture"])
            .env(CHILD, "1")
            .output().unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    for mode in [HaMode::LeaderOnly, HaMode::AllServe] {
        for (served_seconds, expected_retry) in [(299, 4), (300, 2)] {
            tokio::time::timeout(
                Duration::from_secs(600),
                exercise_recovery(mode, served_seconds, expected_retry),
            )
            .await
            .expect("recovery loop did not reach its successor and shut down");
        }
    }
}
