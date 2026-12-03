//! Standalone transport regressions: two fake ConfigSync peers exercise client
//! failover without starting another shared Gateway/Controller topology. Their
//! readiness gate simulates the existing service gate, not a real leader election.

use edgion_common::conf_sync::config::ConfSyncSecurityConfig;
use edgion_common::conf_sync::proto::config_sync_server::{ConfigSync, ConfigSyncServer};
use edgion_common::conf_sync::proto::*;
use edgion_gateway::conf_sync::conf_client::ConfigSyncClient;
use edgion_resources::ResourceKind;
use futures::TryStreamExt;
use parking_lot::Mutex;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

type RpcStream<T> = Pin<Box<dyn futures::Stream<Item = Result<T, Status>> + Send>>;

struct Peer {
    id: &'static str,
    serving: AtomicBool,
    block_info: AtomicBool,
    release_info: Notify,
    info_calls: Mutex<Vec<SocketAddr>>,
    accepted_connections: AtomicUsize,
    rejected: AtomicUsize,
    meta_starts: AtomicUsize,
    changed: watch::Sender<usize>,
    meta: Mutex<Option<mpsc::Sender<Result<ServerMetaEvent, Status>>>>,
    route_list_started: Notify,
    release_route_list: Notify,
    route_watch_started: Notify,
}

impl Peer {
    fn new(id: &'static str) -> Arc<Self> {
        Arc::new(Self {
            id,
            serving: AtomicBool::new(true),
            block_info: AtomicBool::new(false),
            release_info: Notify::new(),
            info_calls: Mutex::new(Vec::new()),
            accepted_connections: AtomicUsize::new(0),
            rejected: AtomicUsize::new(0),
            meta_starts: AtomicUsize::new(0),
            changed: watch::channel(0).0,
            meta: Mutex::new(None),
            route_list_started: Notify::new(),
            release_route_list: Notify::new(),
            route_watch_started: Notify::new(),
        })
    }

    fn calls(&self) -> usize {
        self.info_calls.lock().len()
    }

    async fn wait_for_calls(&self, count: usize) {
        let mut changes = self.changed.subscribe();
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.calls() < count {
                changes.changed().await.unwrap();
            }
        })
        .await
        .expect("peer was not probed before deadline");
    }

    fn close_meta(&self) {
        self.meta.lock().take();
    }
}

#[derive(Clone)]
struct PeerService(Arc<Peer>);

#[tonic::async_trait]
impl ConfigSync for PeerService {
    async fn get_server_info(
        &self,
        request: Request<ServerInfoRequest>,
    ) -> Result<Response<ServerInfoResponse>, Status> {
        self.0.info_calls.lock().push(request.remote_addr().unwrap());
        self.0.changed.send_modify(|version| *version += 1);
        if self.0.block_info.load(Ordering::SeqCst) {
            self.0.release_info.notified().await;
        }
        if !self.0.serving.load(Ordering::SeqCst) {
            self.0.rejected.fetch_add(1, Ordering::SeqCst);
            self.0.changed.send_modify(|version| *version += 1);
            return Err(Status::unavailable("configuration service is not serving"));
        }
        Ok(Response::new(ServerInfoResponse {
            server_id: self.0.id.into(),
            supported_kinds: Vec::new(),
        }))
    }

    async fn list(&self, request: Request<ListRequest>) -> Result<Response<ListResponse>, Status> {
        assert_eq!(request.into_inner().kind, "HTTPRoute");
        if !self.0.serving.load(Ordering::SeqCst) {
            return Err(Status::unavailable("configuration service is not serving"));
        }
        self.0.route_list_started.notify_one();
        self.0.release_route_list.notified().await;
        let data = serde_json::to_vec(&serde_json::json!([{
            "apiVersion": "gateway.networking.k8s.io/v1", "kind": "HTTPRoute",
            "metadata": {"name": "pay", "namespace": "test"},
            "spec": {"rules": [{"backendRefs": [{"name": self.0.id, "port": 80}]}]}
        }]))
        .unwrap();
        Ok(Response::new(ListResponse {
            encoding: PayloadEncoding::Identity as i32,
            uncompressed_size: data.len() as u64,
            data: data.into(),
            sync_version: 1,
            server_id: self.0.id.into(),
        }))
    }

    type WatchStream = RpcStream<WatchResponse>;
    async fn watch(&self, request: Request<WatchRequest>) -> Result<Response<Self::WatchStream>, Status> {
        let request = request.into_inner();
        assert_eq!(request.kind, "HTTPRoute");
        assert_eq!(request.expected_server_id, self.0.id);
        self.0.route_watch_started.notify_one();
        Ok(Response::new(Box::pin(futures::stream::pending())))
    }

    type WatchServerMetaStream = RpcStream<ServerMetaEvent>;
    async fn watch_server_meta(
        &self,
        _: Request<WatchServerMetaRequest>,
    ) -> Result<Response<Self::WatchServerMetaStream>, Status> {
        if !self.0.serving.load(Ordering::SeqCst) {
            return Err(Status::unavailable("configuration service is not serving"));
        }
        let (sender, receiver) = mpsc::channel(1);
        sender
            .try_send(Ok(ServerMetaEvent {
                server_id: self.0.id.into(),
                gateway_instance_count: 1,
                timestamp: 0,
            }))
            .unwrap();
        *self.0.meta.lock() = Some(sender);
        self.0.meta_starts.fetch_add(1, Ordering::SeqCst);
        self.0.changed.send_modify(|version| *version += 1);
        Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
    }
}

// Abort-on-drop also cleans up when a regression assertion panics.
struct Task(JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn serve(peer: Arc<Peer>) -> (String, Task) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let incoming = futures::stream::unfold(listener, |listener| async {
        let next = listener.accept().await.map(|(socket, _)| socket);
        Some((next, listener))
    });
    (address, serve_incoming(peer, incoming))
}

fn serve_incoming(
    peer: Arc<Peer>,
    incoming: impl futures::Stream<Item = std::io::Result<tokio::net::TcpStream>> + Send + 'static,
) -> Task {
    Task(tokio::spawn(async move {
        let accepting_peer = peer.clone();
        let incoming = incoming.inspect_ok(move |_| {
            accepting_peer.accepted_connections.fetch_add(1, Ordering::SeqCst);
        });
        tonic::transport::Server::builder()
            .add_service(ConfigSyncServer::new(PeerService(peer)))
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    }))
}

async fn wait_for_server(client: &ConfigSyncClient, id: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while client.get_config_client().current_server_id() != id {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("metadata session did not reach the expected peer");
}

#[tokio::test]
async fn verified_candidate_reuses_connection_and_recovers_sessions() {
    // Keep all cases sequential: production reload generations are process-global.
    let a = Peer::new("peer-a");
    let b = Peer::new("peer-b");
    let (a_addr, _a_task) = serve(a.clone()).await;
    let (b_addr, _b_task) = serve(b.clone()).await;
    let security: ConfSyncSecurityConfig = serde_json::from_value(serde_json::json!({
        "certs": [{"name": "test", "skip_tls": true}]
    }))
    .unwrap();
    let client = Arc::new(
        ConfigSyncClient::new(
            vec![a_addr, b_addr],
            "failover-test".into(),
            Duration::from_secs(2),
            &security,
        )
        .await
        .unwrap(),
    );
    // Identify the initial peer without assuming the once-shuffled address order.
    let initial = client.get_server_info().await.unwrap();
    let (old, candidate) = if initial.server_id == a.id { (a, b) } else { (b, a) };
    old.serving.store(false, Ordering::SeqCst);
    candidate.block_info.store(true, Ordering::SeqCst);
    let bootstrap_client = client.clone();
    let mut bootstrap = tokio::spawn(async move { bootstrap_client.bootstrap_server_info().await });
    let bootstrap_abort = AbortOnDrop(bootstrap.abort_handle());
    candidate.wait_for_calls(1).await;

    // An in-flight candidate probe must not become the installed RPC client.
    let old_calls = old.calls();
    assert_eq!(
        client.get_server_info().await.unwrap_err().code(),
        tonic::Code::Unavailable
    );
    assert_eq!(old.calls(), old_calls + 1);
    assert_eq!(candidate.calls(), 1);
    candidate.block_info.store(false, Ordering::SeqCst);
    candidate.release_info.notify_one();
    let selected = tokio::time::timeout(Duration::from_secs(10), &mut bootstrap)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(selected.server_id, candidate.id);
    drop(bootstrap_abort);
    assert_eq!(client.get_server_info().await.unwrap().server_id, candidate.id);
    let sockets = candidate.info_calls.lock().clone();
    assert!(sockets.len() >= 2);
    assert!(
        sockets.iter().all(|socket| *socket == sockets[0]),
        "the probed channel must be reused"
    );

    let session = Task(tokio::spawn(client.clone().run_leader_session()));
    wait_for_server(&client, candidate.id).await;
    candidate.serving.store(false, Ordering::SeqCst);
    let old_rejections = old.rejected.load(Ordering::SeqCst);
    candidate.close_meta();
    let mut changes = old.changed.subscribe();
    tokio::time::timeout(Duration::from_secs(20), async {
        while old.rejected.load(Ordering::SeqCst) == old_rejections {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("unavailable alternative must be rejected");
    // Both peers were unavailable. A later recovered peer must still be found.
    old.serving.store(true, Ordering::SeqCst);
    wait_for_server(&client, old.id).await;
    assert_eq!(client.get_server_info().await.unwrap().server_id, old.id);

    // The alternative remains unavailable, but the original active address can
    // serve again. Discovery must include it instead of skipping it forever.
    let candidate_calls = candidate.calls();
    let old_calls = old.calls();
    let old_sessions = old.meta_starts.load(Ordering::SeqCst);
    old.close_meta();
    candidate.wait_for_calls(candidate_calls + 1).await;
    old.wait_for_calls(old_calls + 1).await;
    let mut changes = old.changed.subscribe();
    tokio::time::timeout(Duration::from_secs(20), async {
        while old.meta_starts.load(Ordering::SeqCst) == old_sessions {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the original peer must establish a fresh metadata session");
    assert_eq!(client.get_server_info().await.unwrap().server_id, old.id);
    drop(session);
    single_service_reselects_peer(&security).await;
    stalled_unary_body_is_bounded(&security).await;
    single_address_bootstrap_exhausts_budget(&security).await;
}

async fn single_address_bootstrap_exhausts_budget(security: &ConfSyncSecurityConfig) {
    let peer = Peer::new("unavailable");
    peer.serving.store(false, Ordering::SeqCst);
    let (address, _server) = serve(peer.clone()).await;
    let client = ConfigSyncClient::new(vec![address], "cold-start".into(), Duration::from_secs(2), security)
        .await
        .unwrap();
    let start = tokio::time::Instant::now();
    let error = tokio::time::timeout(Duration::from_secs(60), client.bootstrap_server_info())
        .await
        .expect("single-address bootstrap must finish its retry budget")
        .unwrap_err();
    assert!(error.to_string().contains("after 20 attempts"));
    assert!(start.elapsed() >= Duration::from_secs(19 * 2));
    assert_eq!(peer.calls(), 20);
    assert_eq!(peer.accepted_connections.load(Ordering::SeqCst), 20);
}

async fn single_service_reselects_peer(security: &ConfSyncSecurityConfig) {
    let a = Peer::new("original-leader");
    let b = Peer::new("successor");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (to_a, incoming_a) = mpsc::channel(4);
    let (to_b, incoming_b) = mpsc::channel(4);
    let _a_server = serve_incoming(a.clone(), ReceiverStream::new(incoming_a));
    let _b_server = serve_incoming(b.clone(), ReceiverStream::new(incoming_b));
    // Route at accept time, like a leader Service. Moving its endpoint can
    // never move an established connection. Keep both HTTP/2 servers alive.
    let (select_b, selected) = watch::channel(false);
    let _service = Task(tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let target = if *selected.borrow() { &to_b } else { &to_a };
            target.send(Ok(socket)).await.unwrap();
        }
    }));
    let client = Arc::new(
        ConfigSyncClient::new(
            vec![address],
            "single-service".into(),
            Duration::from_secs(20),
            security,
        )
        .await
        .unwrap(),
    );
    assert_eq!(client.bootstrap_server_info().await.unwrap().server_id, a.id);
    let _session = Task(tokio::spawn(client.clone().run_leader_session()));
    wait_for_server(&client, a.id).await;
    let config = client.get_config_client();
    let routes = config.get_dyn_cache(ResourceKind::HTTPRoute).unwrap();
    let assert_applied = |peer: &Peer| {
        assert!(routes.is_ready());
        assert_eq!(routes.observation().server_id.as_deref(), Some(peer.id));
        let cached = routes.list_json_dyn();
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0]["spec"]["rules"][0]["backendRefs"][0]["name"], peer.id);
    };
    a.release_route_list.notify_one();
    routes.start_watch_dyn(Duration::from_secs(30)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), a.route_watch_started.notified())
        .await
        .expect("the Gateway must apply A's route before handoff");
    assert_applied(&a);
    a.serving.store(false, Ordering::SeqCst);
    a.close_meta();
    // Force one fresh dial back to the demoted pod before Service propagation.
    a.wait_for_calls(2).await;
    let sockets = a.info_calls.lock().clone();
    assert_ne!(sockets[0], sockets[1]);
    assert_eq!(client.get_config_client().current_server_id(), a.id);
    assert_applied(&a);
    select_b.send(true).unwrap();
    wait_for_server(&client, b.id).await;
    assert_eq!(b.meta_starts.load(Ordering::SeqCst), 1);
    tokio::time::timeout(Duration::from_secs(10), b.route_list_started.notified())
        .await
        .expect("the route subscription must start its relist on B");
    // B already owns the installed meta and resource clients. Its pending
    // List must not disturb the last applied snapshot or cache readiness.
    assert_applied(&a);
    b.release_route_list.notify_one();
    tokio::time::timeout(Duration::from_secs(10), b.route_watch_started.notified())
        .await
        .expect("the Gateway must install B's route before starting Watch");
    assert_applied(&b);
    assert_eq!(client.get_server_info().await.unwrap().server_id, b.id);
    let sockets = b.info_calls.lock();
    assert_eq!(sockets.len(), 2);
    assert_eq!(sockets[0], sockets[1], "the probed transport must be installed");
}

struct AbortOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn stalled_unary_body_is_bounded(security: &ConfSyncSecurityConfig) {
    // Send successful HTTP/2 response headers, then leave the unary body open.
    // Endpoint header timeouts alone cannot bound this complete RPC exchange.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let headers_sent = Arc::new(Notify::new());
    let headers_signal = headers_sent.clone();
    let _server = Task(tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let mut open_streams = Vec::new();
        while let Some(request) = connection.accept().await {
            let (request, mut response) = request.unwrap();
            let headers = http::Response::builder()
                .status(200)
                .header("content-type", "application/grpc")
                .body(())
                .unwrap();
            open_streams.push((request, response.send_response(headers, false).unwrap()));
            headers_signal.notify_one();
        }
    }));
    let client = ConfigSyncClient::new(
        vec![address],
        "stalled-body".into(),
        Duration::from_millis(200),
        security,
    )
    .await
    .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), client.get_server_info())
        .await
        .expect("complete unary response body must have a deadline");
    tokio::time::timeout(Duration::from_secs(1), headers_sent.notified())
        .await
        .expect("the test must reach successful response headers before timing out");
    assert_eq!(result.unwrap_err().code(), tonic::Code::DeadlineExceeded);
}
