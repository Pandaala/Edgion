use super::*;
use tokio::sync::oneshot;

#[tokio::test]
async fn shutdown_while_queued_skips_both_tasks() {
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let _active = gate.lock().await;
    let host = ShutdownHandle::new();
    let queued = run_with_election(
        gate.clone(),
        host.signal(),
        |_| async { panic!("queued election started") },
        |_| async { panic!("queued configuration started") },
    );
    tokio::pin!(queued);
    assert!(futures::poll!(&mut queued).is_pending());
    host.shutdown();
    tokio::time::timeout(Duration::from_secs(1), queued)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn local_failure_waits_for_election_cleanup_without_stopping_the_host() {
    let host = ShutdownHandle::new();
    let (finished, mut cleanup) = oneshot::channel();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_with_election(
            Arc::default(),
            host.signal(),
            |mut stop| async move {
                stop.wait().await;
                tokio::task::yield_now().await;
                finished.send(()).unwrap();
            },
            |_| async { anyhow::bail!("local failure") },
        ),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().to_string(), "local failure");
    assert_eq!(cleanup.try_recv(), Ok(()));
    assert!(!host.is_shutdown());
}

#[tokio::test]
#[ignore = "requires a dedicated etcd serving v3election on localhost:2379"]
async fn cancelling_ready_embedded_center_withdraws_config_and_allows_restart() {
    use crate::conf_mgr::ConfMgr;
    use crate::config::conf_center::ConfCenterConfig;

    let config: ConfCenterConfig = edgion_resources::yaml::from_str(&format!(
        "type: etcd
controller_name: edgion.io/gateway-controller
endpoints: ['http://localhost:2379']
key_prefix: /cancel-ready/{}
leader_election:
  grpc_addr: '10.0.0.11:9090'
  admin_addr: '10.0.0.11:8080'",
        uuid::Uuid::new_v4()
    ))
    .unwrap();
    let center = Arc::new(ConfMgr::create(config).await.unwrap());
    let host = ShutdownHandle::new();
    let start = || {
        let center = center.clone();
        let host = host.clone();
        tokio::spawn(async move { center.start_with_shutdown(host).await })
    };

    tokio::time::timeout(Duration::from_secs(30), async {
        let first = start();
        while !center.is_ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let previous = center.config_sync_server().unwrap();
        let leader = center.leader_signal().unwrap();
        assert!(*leader.borrow());
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        while *leader.borrow() || center.is_ready() || center.config_sync_server().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!host.is_shutdown());

        let second = start();
        while !center.is_ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(*leader.borrow());
        assert!(!Arc::ptr_eq(&previous, &center.config_sync_server().unwrap()));
        host.shutdown();
        second.await.unwrap().unwrap();
        assert!(!center.is_ready() && center.config_sync_server().is_none());
    })
    .await
    .expect("the old generation must retire and the new one must serve");
}

#[tokio::test(start_paused = true)]
async fn process_shutdown_reaches_election_during_lifecycle_drain() {
    let host = ShutdownHandle::new();
    let request_stop = host.clone();
    let (finished, cleanup) = oneshot::channel();
    tokio::time::timeout(
        Duration::from_secs(5),
        run_with_election(
            Arc::default(),
            host.signal(),
            |mut stop| async move {
                stop.wait().await;
                finished.send(()).unwrap();
            },
            |_| async move {
                request_stop.shutdown();
                cleanup.await.unwrap();
                Ok(())
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn process_shutdown_during_election_cleanup_preserves_local_error() {
    let host = ShutdownHandle::new();
    let (stopping, stopped) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    let (finished, cleanup) = oneshot::channel();
    let center = run_with_election(
        Arc::default(),
        host.signal(),
        |mut stop| async move {
            stop.wait().await;
            stopping.send(()).unwrap();
            wait.await.unwrap();
            finished.send(()).unwrap();
        },
        |_| async { anyhow::bail!("local failure") },
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, ()) = tokio::join!(center, async {
            stopped.await.unwrap();
            host.shutdown();
        });
        assert_eq!(result.unwrap_err().to_string(), "local failure");
        release.send(()).unwrap();
        cleanup.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn restart_waits_for_cancelled_configuration_and_election_to_drain() {
    let host = ShutdownHandle::new();
    let gate = Arc::default();
    let (started, ready) = oneshot::channel();
    let (release_config, config_drain) = oneshot::channel();
    let (release_election, election_drain) = oneshot::channel();
    let (stopping, config_stopped) = oneshot::channel();
    let task = tokio::spawn(run_with_election(
        Arc::clone(&gate),
        host.signal(),
        |mut stop| async move {
            stop.wait().await;
            election_drain.await.unwrap();
        },
        |local| async move {
            started.send(()).unwrap();
            local.signal().wait().await;
            stopping.send(()).unwrap();
            config_drain.await.unwrap();
            Ok(())
        },
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        ready.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        config_stopped.await.unwrap();
        let (admitted, mut admission) = oneshot::channel();
        let next = run_with_election(
            gate,
            host.signal(),
            |mut stop| async move { stop.wait().await },
            |_| async move {
                admitted.send(()).unwrap();
                Ok(())
            },
        );
        tokio::pin!(next);
        assert!(futures::poll!(&mut next).is_pending());
        release_config.send(()).unwrap();
        tokio::task::yield_now().await;
        assert!(futures::poll!(&mut next).is_pending());
        assert_eq!(admission.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        release_election.send(()).unwrap();
        next.await.unwrap();
        admission.await.unwrap();
    })
    .await
    .unwrap();
    assert!(!host.is_shutdown());
}
