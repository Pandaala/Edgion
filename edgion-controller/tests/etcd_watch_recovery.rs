use std::sync::Arc;
use std::time::Duration;

use edgion_common::link_sys_core::providers::etcd::{EtcdBootstrapConfig, EtcdLinkClient};
use edgion_controller::conf_mgr::conf_center::etcd::{
    event::{EtcdDocument, EtcdEvent},
    watcher::EtcdWatcher,
};
use etcd_client::proto::{
    PbCompactionRequest, PbCompactionResponse, PbDeleteRequest, PbDeleteResponse, PbKvServer, PbKvService,
    PbPutRequest, PbPutResponse, PbRangeRequest, PbRangeResponse, PbRangeStreamResponse, PbTxnRequest, PbTxnResponse,
};
use etcd_client::proto::{
    PbEvent, PbKeyValue, PbResponseHeader, PbWatchRequest, PbWatchRequestUnion, PbWatchResponse, PbWatchServer,
    PbWatchService,
};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status, Streaming};

struct Snapshot(watch::Receiver<i64>);

#[tonic::async_trait]
impl PbKvService for Snapshot {
    type RangeStreamStream = ReceiverStream<Result<PbRangeStreamResponse, Status>>;

    async fn range(&self, request: Request<PbRangeRequest>) -> Result<Response<PbRangeResponse>, Status> {
        assert_eq!(request.into_inner().key, b"/edgion/conf/");
        Ok(Response::new(PbRangeResponse {
            header: Some(PbResponseHeader {
                revision: *self.0.borrow(),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    async fn range_stream(&self, _: Request<PbRangeRequest>) -> Result<Response<Self::RangeStreamStream>, Status> {
        Err(Status::unimplemented("unused in watch recovery test"))
    }

    async fn put(&self, _: Request<PbPutRequest>) -> Result<Response<PbPutResponse>, Status> {
        Err(Status::unimplemented("unused in watch recovery test"))
    }

    async fn delete_range(&self, _: Request<PbDeleteRequest>) -> Result<Response<PbDeleteResponse>, Status> {
        Err(Status::unimplemented("unused in watch recovery test"))
    }

    async fn txn(&self, _: Request<PbTxnRequest>) -> Result<Response<PbTxnResponse>, Status> {
        Err(Status::unimplemented("unused in watch recovery test"))
    }

    async fn compact(&self, _: Request<PbCompactionRequest>) -> Result<Response<PbCompactionResponse>, Status> {
        Err(Status::unimplemented("unused in watch recovery test"))
    }
}

type ResponseSender = mpsc::Sender<Result<PbWatchResponse, Status>>;

struct WatchService(mpsc::Sender<(i64, ResponseSender)>);

#[tonic::async_trait]
impl PbWatchService for WatchService {
    type WatchStream = ReceiverStream<Result<PbWatchResponse, Status>>;

    async fn watch(&self, request: Request<Streaming<PbWatchRequest>>) -> Result<Response<Self::WatchStream>, Status> {
        let first = request.into_inner().message().await?.expect("missing watch request");
        let Some(PbWatchRequestUnion::CreateRequest(create)) = first.request_union else {
            panic!("expected watch creation");
        };
        let (tx, rx) = mpsc::channel(4);
        self.0.send((create.start_revision, tx)).await.unwrap();
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

#[tokio::test]
async fn canceled_open_watch_resumes_from_checkpoint_and_backs_off_on_rejection() {
    use edgion_controller::conf_mgr::sync_runtime::ShutdownHandle;
    use tokio::time::{timeout, Instant};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = EtcdBootstrapConfig {
        endpoints: vec![format!("http://{}", listener.local_addr().unwrap())],
        auth: None,
        tls: None,
        timeout: None,
        keep_alive: None,
        namespace: None,
    };
    let client = Arc::new(EtcdLinkClient::from_bootstrap("test/watch-recovery", config).unwrap());
    let watcher = EtcdWatcher::new(client.clone(), "/edgion");
    let (requests, mut attempts) = mpsc::channel(1);
    let (snapshot_revision, snapshot) = watch::channel(40);
    let server = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(PbKvServer::new(Snapshot(snapshot)))
            .add_service(PbWatchServer::new(WatchService(requests)))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    client.init().await.unwrap();
    watcher.prime().await.unwrap();
    let mut events = watcher.subscribe("HTTPRoute").await;
    watcher.dispatch_init(&["HTTPRoute"]).await.unwrap();
    assert!(matches!(events.recv().await.unwrap(), EtcdEvent::Init));
    assert!(matches!(events.recv().await.unwrap(), EtcdEvent::InitDone));
    let shutdown = ShutdownHandle::new();
    let signal = shutdown.signal();
    let runtime = tokio::spawn(async move { watcher.run_runtime(signal).await });

    let created = PbWatchResponse {
        created: true,
        ..Default::default()
    };
    let canceled = PbWatchResponse {
        canceled: true,
        header: Some(PbResponseHeader {
            revision: 100,
            ..Default::default()
        }),
        ..Default::default()
    };
    let key = "/edgion/conf/HTTPRoute/default/route";
    let put = |revision| PbWatchResponse {
        events: vec![PbEvent {
            kv: Some(PbKeyValue {
                key: key.as_bytes().to_vec(),
                mod_revision: revision,
                value: format!("document {revision}").into_bytes(),
                ..Default::default()
            }),
            ..Default::default()
        }],
        ..Default::default()
    };

    timeout(Duration::from_secs(25), async {
        let (start, first) = attempts.recv().await.unwrap();
        assert_eq!(start, 41);
        first.send(Ok(created.clone())).await.unwrap();
        first.send(Ok(put(42))).await.unwrap();
        assert!(matches!(events.recv().await.unwrap(), EtcdEvent::Apply { .. }));
        first.send(Ok(canceled.clone())).await.unwrap();

        // Keep each response sender alive so EOF cannot cause the reconnect.
        let (start, mut attempt) = attempts.recv().await.unwrap();
        assert_eq!(start, 43);
        for backoff_secs in [2, 4] {
            let rejected_at = Instant::now();
            attempt.send(Ok(PbWatchResponse { created: true, ..canceled.clone() })).await.unwrap();
            let (start, next) = attempts.recv().await.unwrap();
            assert!(rejected_at.elapsed() >= Duration::from_secs(backoff_secs));
            assert_eq!(start, 43);
            attempt = next;
        }
        attempt.send(Ok(created)).await.unwrap();
        attempt.send(Ok(put(43))).await.unwrap();
        assert!(matches!(events.recv().await.unwrap(), EtcdEvent::Apply { key: actual, content: EtcdDocument::Text(value) } if actual == key && value == "document 43"));
        // Without the successful create reset this cancellation would wait eight seconds.
        let canceled_at = Instant::now();
        attempt.send(Ok(canceled.clone())).await.unwrap();
        let (start, compacted) = timeout(Duration::from_secs(2), attempts.recv())
            .await.expect("accepted watch must reset backoff to one second").unwrap();
        assert!(canceled_at.elapsed() >= Duration::from_secs(1));
        assert_eq!(start, 44);

        // The empty replacement snapshot removes the route at a revision distinct
        // from both the compaction boundary and the cancellation response header.
        snapshot_revision.send(120).unwrap();
        compacted.send(Ok(PbWatchResponse { compact_revision: 90, ..canceled.clone() })).await.unwrap();
        let (start, resumed) = attempts.recv().await.unwrap();
        assert_eq!(start, 121);
        assert!(matches!(events.try_recv().unwrap(), EtcdEvent::Delete { key: actual } if actual == key));

        resumed.send(Ok(canceled)).await.unwrap();
        resumed.closed().await;
        shutdown.shutdown();
        timeout(Duration::from_millis(750), runtime).await.unwrap().unwrap().unwrap();
    }).await.expect("watch recovery timed out");
    client.shutdown().await.unwrap();
    server.abort();
}
