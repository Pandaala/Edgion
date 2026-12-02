//! An owned mTLS ConfigSync peer exposes the certificate on each real connection
//! and lets the test disconnect that exact socket. No Gateway/Controller processes
//! or shared integration listeners are needed.

use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use edgion_common::conf_sync::config::{ConfSyncSecurityConfig, ConfSyncTlsConfig};
use edgion_common::conf_sync::proto::config_sync_server::{ConfigSync, ConfigSyncServer};
use edgion_common::conf_sync::proto::*;
use edgion_gateway::conf_sync::conf_client::cert_watch::{spawn_client_cert_watcher, CertPaths};
use edgion_gateway::conf_sync::conf_client::{current_reload_generation, ConfigSyncClient};
use edgion_resources::rate_limit_local_config::get_gateway_instance_count;
use futures::TryStreamExt;
use metrics_exporter_prometheus::PrometheusBuilder;
use rcgen::{BasicConstraints, Certificate, CertificateParams, IsCa, Issuer, KeyPair};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tokio_util::sync::CancellationToken;
use tonic::transport::{Identity, ServerTlsConfig};
use tonic::{Request, Response, Status};

const DEADLINE: Duration = Duration::from_secs(10);
type MetaSender = mpsc::Sender<Result<ServerMetaEvent, Status>>;

struct Peer {
    watches: mpsc::UnboundedSender<MetaSender>,
}

#[tonic::async_trait]
impl ConfigSync for Peer {
    async fn get_server_info(
        &self,
        request: Request<ServerInfoRequest>,
    ) -> Result<Response<ServerInfoResponse>, Status> {
        let certs = request.peer_certs().expect("client authentication is required");
        Ok(Response::new(ServerInfoResponse {
            server_id: hex::encode(Sha256::digest(&certs[0])),
            ..Default::default()
        }))
    }

    async fn list(&self, _: Request<ListRequest>) -> Result<Response<ListResponse>, Status> {
        Err(Status::unimplemented("unused"))
    }

    type WatchStream = ReceiverStream<Result<WatchResponse, Status>>;
    async fn watch(&self, _: Request<WatchRequest>) -> Result<Response<Self::WatchStream>, Status> {
        Err(Status::unimplemented("unused"))
    }

    type WatchServerMetaStream = ReceiverStream<Result<ServerMetaEvent, Status>>;
    async fn watch_server_meta(
        &self,
        _: Request<WatchServerMetaRequest>,
    ) -> Result<Response<Self::WatchServerMetaStream>, Status> {
        let (tx, rx) = mpsc::channel(1);
        self.watches.send(tx).unwrap();
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

struct Leaf {
    cert: Certificate,
    key: KeyPair,
    not_after: i64,
}

impl Leaf {
    fn issue(issuer: &Issuer<'_, KeyPair>, not_before: OffsetDateTime, not_after: OffsetDateTime) -> Self {
        let mut params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        params.not_before = not_before;
        params.not_after = not_after;
        let key = KeyPair::generate().unwrap();
        Self {
            cert: params.signed_by(&key, issuer).unwrap(),
            key,
            not_after: not_after.unix_timestamp(),
        }
    }

    fn write(&self, tls: &ConfSyncTlsConfig) {
        std::fs::write(tls.cert_path(), self.cert.pem()).unwrap();
        std::fs::write(tls.key_path(), self.key.serialize_pem()).unwrap();
    }
}

async fn wait_until(predicate: impl Fn() -> bool) {
    tokio::time::timeout(DEADLINE, async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("expected state before deadline");
}

async fn send_on_watch(stream: &MetaSender, count: u32) {
    stream
        .send(Ok(ServerMetaEvent {
            server_id: "rotation-test".into(),
            gateway_instance_count: count,
            ..Default::default()
        }))
        .await
        .unwrap();
    wait_until(|| get_gateway_instance_count() == count).await;
}

async fn assert_peer_identity(client: &ConfigSyncClient, leaf: &Leaf) {
    let actual = tokio::time::timeout(DEADLINE, async {
        loop {
            // A request racing a closed socket can fail before tonic notices
            // EOF. Never invoke Gateway's application-level recovery here.
            if let Ok(info) = client.get_server_info().await {
                return info.server_id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("peer must complete an authenticated RPC");
    assert_eq!(actual, hex::encode(Sha256::digest(leaf.cert.der())));
}

// Exactly one accepted socket per successful dial: a failed first handshake
// followed by a successful retry must not pass the wire assertion.
fn take_only_socket(sockets: &mut mpsc::UnboundedReceiver<TcpStream>) -> TcpStream {
    let socket = sockets.try_recv().expect("one newly accepted socket");
    assert!(matches!(sockets.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    socket
}

fn watch_files(client: &Arc<ConfigSyncClient>, tls: &ConfSyncTlsConfig) -> CancellationToken {
    let shutdown = CancellationToken::new();
    spawn_client_cert_watcher(
        client.clone(),
        CertPaths {
            cert: tls.cert_path(),
            key: tls.key_path(),
            ca: tls.ca_path(),
        },
        shutdown.clone(),
    );
    shutdown
}

#[tokio::test]
async fn regular_renewal_preserves_watch_and_every_real_dial_selects_current_material() {
    rustls::crypto::ring::default_provider().install_default().unwrap();
    let recorder = PrometheusBuilder::new().build_recorder();
    let metrics = recorder.handle();
    metrics::set_global_recorder(recorder).unwrap();
    let reload_gauge_is = |expected: u8| {
        let sample = format!(
            r#"edgion_system_error_state{{component="conf_sync_client",reason="cert_reload_invalid"}} {expected}"#
        );
        metrics.render().lines().any(|line| line == sample)
    };
    let now = OffsetDateTime::now_utc();
    let start = now - time::Duration::days(1);
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let server_leaf = Leaf::issue(&issuer, start, now + time::Duration::days(90));
    let original = Leaf::issue(&issuer, start, now + time::Duration::days(10));
    let initial = Leaf::issue(&issuer, start, now + time::Duration::days(20));
    let renewed = Leaf::issue(&issuer, start, now + time::Duration::days(30));
    let dir = tempfile::tempdir().unwrap();
    let tls = ConfSyncTlsConfig {
        name: None,
        cert: dir.path().join("client.pem").to_str().unwrap().into(),
        key: dir.path().join("client.key").to_str().unwrap().into(),
        ca: dir.path().join("ca.pem").to_str().unwrap().into(),
        skip_tls: false,
    };
    // Renaming the symlink target later makes the key unreadable even as root,
    // without generating a rename notification in the watched directory.
    let keys = tempfile::tempdir().unwrap();
    let key = keys.path().join("active.key");
    std::os::unix::fs::symlink(&key, tls.key_path()).unwrap();
    std::fs::write(tls.ca_path(), ca.pem()).unwrap();
    original.write(&tls);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (accepted, mut sockets) = mpsc::unbounded_channel();
    let incoming = TcpListenerStream::new(listener).and_then(move |socket| {
        let captured = socket.into_std().and_then(|socket| {
            accepted.send(socket.try_clone()?).unwrap();
            tokio::net::TcpStream::from_std(socket)
        });
        std::future::ready(captured)
    });
    let (watches, mut opened) = mpsc::unbounded_channel();
    let server_tls = ServerTlsConfig::new()
        .identity(Identity::from_pem(
            server_leaf.cert.pem(),
            server_leaf.key.serialize_pem(),
        ))
        .client_ca_root(tonic::transport::Certificate::from_pem(ca.pem()));
    let server = tokio::spawn(
        tonic::transport::Server::builder()
            .tls_config(server_tls)
            .unwrap()
            .add_service(ConfigSyncServer::new(Peer { watches }))
            .serve_with_incoming(incoming),
    );
    let security = ConfSyncSecurityConfig {
        certs: vec![tls.clone()],
        ..Default::default()
    };
    let client = Arc::new(
        ConfigSyncClient::new(vec![address.clone()], "test".into(), DEADLINE, &security)
            .await
            .unwrap(),
    );
    let generation = current_reload_generation();

    // Rotate after the lazy channel is created but before any watcher or dial.
    initial.write(&tls);
    assert_peer_identity(&client, &initial).await;
    let initial_socket = take_only_socket(&mut sockets);
    let session = tokio::spawn(client.clone().run_leader_session());
    let watch = tokio::time::timeout(DEADLINE, opened.recv()).await.unwrap().unwrap();
    send_on_watch(&watch, 2).await;

    // Rotate again before watcher startup. No more edits or failed network
    // operations can help the watcher catch up during this assertion.
    renewed.write(&tls);
    let shutdown = watch_files(&client, &tls);
    wait_until(|| client.installed_cert_validity().unwrap().not_after == renewed.not_after).await;
    send_on_watch(&watch, 3).await;
    assert!(!generation.is_cancelled());
    assert!(matches!(opened.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    assert_peer_identity(&client, &initial).await;

    // Retain the same Channel and eliminate application recovery and
    // filesystem notifications as possible sources of subsequent refreshes.
    session.abort();
    assert!(session.await.unwrap_err().is_cancelled());
    shutdown.cancel();
    initial_socket.shutdown(Shutdown::Both).unwrap();
    assert_peer_identity(&client, &renewed).await;
    let renewed_socket = take_only_socket(&mut sockets);

    // Use the real X.509 clock. B is invalid on this dial and eligible on a
    // later dial without a second file edit.
    let not_before = OffsetDateTime::now_utc() + time::Duration::seconds(5);
    let future = Leaf::issue(&issuer, not_before, now + time::Duration::days(40));
    future.write(&tls);
    renewed_socket.shutdown(Shutdown::Both).unwrap();
    assert_peer_identity(&client, &renewed).await;
    let fallback_socket = take_only_socket(&mut sockets);
    wait_until(|| OffsetDateTime::now_utc() >= not_before).await;
    fallback_socket.shutdown(Shutdown::Both).unwrap();
    assert_peer_identity(&client, &future).await;
    let _ = take_only_socket(&mut sockets);
    assert!(!generation.is_cancelled());
    drop(client);

    // Isolate the watcher's periodic backstop with a lazy channel that never
    // dials. Publish a future leaf before registering the watcher, so no
    // post-start file edit or new handshake can cause its eventual adoption.
    let idle = Arc::new(
        ConfigSyncClient::new(vec![address], "idle".into(), DEADLINE, &security)
            .await
            .unwrap(),
    );
    let not_before = OffsetDateTime::now_utc() + time::Duration::seconds(5);
    let quiet = Leaf::issue(&issuer, not_before, now + time::Duration::days(50));
    quiet.write(&tls);
    let shutdown = watch_files(&idle, &tls);
    wait_until(|| reload_gauge_is(1)).await;
    assert_eq!(idle.installed_cert_validity().unwrap().not_after, future.not_after);
    wait_until(|| OffsetDateTime::now_utc() >= not_before).await;
    assert_eq!(idle.installed_cert_validity().unwrap().not_after, future.not_after);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(300)).await;
    tokio::time::resume();
    wait_until(|| idle.installed_cert_validity().unwrap().not_after == quiet.not_after).await;
    assert!(matches!(sockets.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    assert!(reload_gauge_is(0));

    // The watcher has reconciled successfully. Only the first physical dial
    // encounters the missing key and authenticates with its cached identity.
    let original_meta = std::fs::metadata(&key).unwrap();
    let saved = keys.path().join("saved.key");
    std::fs::rename(&key, &saved).unwrap();
    assert_peer_identity(&idle, &quiet).await;
    let _socket = take_only_socket(&mut sockets);
    assert!(reload_gauge_is(1));
    let session = tokio::spawn(idle.clone().run_leader_session());
    let watch = tokio::time::timeout(DEADLINE, opened.recv()).await.unwrap().unwrap();
    send_on_watch(&watch, 4).await;
    std::fs::rename(saved, &key).unwrap();
    let restored = std::fs::metadata(&key).unwrap();
    assert_eq!(restored.len(), original_meta.len());
    assert_eq!(restored.modified().unwrap(), original_meta.modified().unwrap());

    assert!(reload_gauge_is(1));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(300)).await;
    tokio::time::resume();
    wait_until(|| reload_gauge_is(0)).await;
    send_on_watch(&watch, 5).await;
    assert!(matches!(opened.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    assert!(matches!(sockets.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    session.abort();
    shutdown.cancel();
    server.abort();
}
