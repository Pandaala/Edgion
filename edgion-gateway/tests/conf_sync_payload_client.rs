//! Standalone transport regression with two owned fake ConfigSync peers, not a
//! second Gateway/Controller topology. An oversized metadata response isolates
//! production client construction limits from resource parsing and publication.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use edgion_common::conf_sync::config::ConfSyncSecurityConfig;
use edgion_common::conf_sync::payload::MAX_MESSAGE_BYTES;
use edgion_common::conf_sync::proto::config_sync_server::{ConfigSync, ConfigSyncServer};
use edgion_common::conf_sync::proto::*;
use edgion_gateway::conf_sync::conf_client::{current_reload_generation, ConfigSyncClient};
use edgion_resources::rate_limit_local_config::get_gateway_instance_count;
use futures::StreamExt;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Certificate, Identity, ServerTlsConfig};
use tonic::{Request, Response, Status};

const RESPONSE_BYTES: usize = 5 * 1024 * 1024;
const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(2);
type RpcStream<T> = Pin<Box<dyn futures::Stream<Item = Result<T, Status>> + Send>>;

struct Peer {
    id: &'static str,
    serving: AtomicBool,
    reject_next_probe: AtomicBool,
    delay_next_handshake: AtomicBool,
    accepted_socket: parking_lot::Mutex<Option<std::net::TcpStream>>,
}

#[derive(Clone)]
struct PeerService(Arc<Peer>);

#[tonic::async_trait]
impl ConfigSync for PeerService {
    async fn get_server_info(&self, _: Request<ServerInfoRequest>) -> Result<Response<ServerInfoResponse>, Status> {
        if self.0.reject_next_probe.swap(false, Ordering::SeqCst) || !self.0.serving.load(Ordering::SeqCst) {
            return Err(Status::unavailable("test peer unavailable"));
        }
        Ok(Response::new(ServerInfoResponse {
            server_id: self.0.id.into(),
            supported_kinds: vec!["x".repeat(RESPONSE_BYTES)],
        }))
    }

    async fn list(&self, _: Request<ListRequest>) -> Result<Response<ListResponse>, Status> {
        Err(Status::unimplemented("resource parsing is outside this transport test"))
    }

    type WatchStream = RpcStream<WatchResponse>;
    async fn watch(&self, _: Request<WatchRequest>) -> Result<Response<Self::WatchStream>, Status> {
        Err(Status::unimplemented("watch lifecycle is outside this transport test"))
    }

    type WatchServerMetaStream = RpcStream<ServerMetaEvent>;
    async fn watch_server_meta(
        &self,
        _: Request<WatchServerMetaRequest>,
    ) -> Result<Response<Self::WatchServerMetaStream>, Status> {
        let id = self.0.id;
        let events = futures::stream::iter([1, 2]).then(move |count| async move {
            if count == 2 {
                tokio::time::sleep(2 * TRANSPORT_TIMEOUT).await;
            }
            Ok(ServerMetaEvent {
                server_id: id.into(),
                gateway_instance_count: count,
                ..Default::default()
            })
        });
        Ok(Response::new(Box::pin(events.chain(futures::stream::pending()))))
    }
}

struct ServerTask(JoinHandle<()>);
impl Drop for ServerTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn serve(peer: Arc<Peer>, ca: &str, cert: &str, key: &str) -> (String, ServerTask) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let accepting = peer.clone();
    let incoming = TcpListenerStream::new(listener).then(move |socket| {
        let delay = accepting.delay_next_handshake.swap(false, Ordering::SeqCst);
        let socket = socket.and_then(|socket| {
            let socket = socket.into_std()?;
            *accepting.accepted_socket.lock() = Some(socket.try_clone()?);
            tokio::net::TcpStream::from_std(socket)
        });
        async move {
            if delay {
                tokio::time::sleep(2 * TRANSPORT_TIMEOUT).await;
            }
            socket
        }
    });
    let tls = ServerTlsConfig::new()
        .identity(Identity::from_pem(cert, key))
        .client_ca_root(Certificate::from_pem(ca));
    let task = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .tls_config(tls)
            .unwrap()
            .add_service(ConfigSyncServer::new(PeerService(peer)).max_encoding_message_size(MAX_MESSAGE_BYTES))
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    (address, ServerTask(task))
}

fn leaf(issuer: &rcgen::Issuer<'_, rcgen::KeyPair>) -> (String, String) {
    use rcgen::*;
    let mut params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth, ExtendedKeyUsagePurpose::ClientAuth];
    let key = KeyPair::generate().unwrap();
    (params.signed_by(&key, issuer).unwrap().pem(), key.serialize_pem())
}

fn assert_response(info: &ServerInfoResponse, expected_id: &str) {
    assert_eq!(info.server_id, expected_id);
    assert_eq!(info.supported_kinds.len(), 1);
    assert_eq!(info.supported_kinds[0].len(), RESPONSE_BYTES);
}

#[tokio::test]
async fn large_messages_survive_initial_recovery_and_tls_reload_clients() {
    use rcgen::*;

    rustls::crypto::ring::default_provider().install_default().unwrap();
    // One test keeps all channel generation mutations serial within this binary.
    // No tracing subscriber is installed: never print the oversized metadata.
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::DigitalSignature];
    let ca_key = KeyPair::generate().unwrap();
    let ca = ca_params.self_signed(&ca_key).unwrap().pem();
    let issuer = Issuer::new(ca_params, ca_key);
    let (cert, key) = leaf(&issuer);
    let directory = tempfile::tempdir().unwrap();
    let ca_path = directory.path().join("ca.pem");
    let cert_path = directory.path().join("client.pem");
    let key_path = directory.path().join("client.key");
    std::fs::write(&ca_path, &ca).unwrap();
    std::fs::write(&cert_path, &cert).unwrap();
    std::fs::write(&key_path, &key).unwrap();
    let security: ConfSyncSecurityConfig = serde_json::from_value(serde_json::json!({
        "certs": [{"name": "test", "cert": cert_path, "key": key_path, "ca": ca_path}]
    }))
    .unwrap();
    let a = Arc::new(Peer {
        id: "peer-a",
        serving: AtomicBool::new(true),
        reject_next_probe: AtomicBool::new(false),
        delay_next_handshake: AtomicBool::new(false),
        accepted_socket: Default::default(),
    });
    let b = Arc::new(Peer {
        id: "peer-b",
        serving: AtomicBool::new(true),
        reject_next_probe: AtomicBool::new(false),
        delay_next_handshake: AtomicBool::new(false),
        accepted_socket: Default::default(),
    });
    let (a_addr, _a_server) = serve(a.clone(), &ca, &cert, &key).await;
    let (b_addr, _b_server) = serve(b.clone(), &ca, &cert, &key).await;
    // A fresh connection to the same address can authenticate with the installed
    // identity even while its file is missing. A TLS reload still rejects it.
    let single = Arc::new(
        ConfigSyncClient::new(
            vec![b_addr.clone()],
            "single-address".into(),
            Duration::from_secs(5),
            &security,
        )
        .await
        .unwrap(),
    );
    let validity = single.installed_cert_validity().unwrap();
    std::fs::remove_file(&key_path).unwrap();
    let initial_generation = current_reload_generation();
    assert!(single.reload_client_tls().await.is_err());
    b.reject_next_probe.store(true, Ordering::SeqCst);
    let info = tokio::time::timeout(Duration::from_secs(12), single.bootstrap_server_info())
        .await
        .expect("single-address bootstrap must redial with its loaded mTLS identity")
        .unwrap();
    assert_response(&info, b.id);
    assert!(initial_generation.is_cancelled());
    assert_eq!(single.installed_cert_validity(), Some(validity));
    std::fs::write(&key_path, &key).unwrap();

    let client = Arc::new(
        ConfigSyncClient::new(
            vec![a_addr, b_addr],
            "payload-client-test".into(),
            TRANSPORT_TIMEOUT,
            &security,
        )
        .await
        .unwrap(),
    );
    let initial = client.get_server_info().await.unwrap();
    let (old, next) = if initial.server_id == a.id { (a, b) } else { (b, a) };
    assert_response(&initial, old.id);
    drop(initial);

    old.serving.store(false, Ordering::SeqCst);
    let recovered = tokio::time::timeout(Duration::from_secs(20), client.bootstrap_server_info())
        .await
        .expect("recovery exceeded deadline")
        .unwrap();
    assert_response(&recovered, next.id);
    drop(recovered);

    // Replace the identity with a distinct valid key and certificate. The real
    // reload entry point validates files without retiring the current channel.
    let (renewed_cert, renewed_key) = leaf(&issuer);
    std::fs::write(&cert_path, renewed_cert).unwrap();
    std::fs::write(&key_path, renewed_key).unwrap();
    let generation = current_reload_generation();
    client.reload_client_tls().await.unwrap();
    assert!(!generation.is_cancelled());
    assert_response(&client.get_server_info().await.unwrap(), next.id);

    // Both peers can serve. A network disconnect forces a fresh connection
    // to the current peer, whose next TLS handshake exceeds the client budget.
    old.serving.store(true, Ordering::SeqCst);
    next.delay_next_handshake.store(true, Ordering::SeqCst);
    next.accepted_socket
        .lock()
        .take()
        .unwrap()
        .shutdown(std::net::Shutdown::Both)
        .unwrap();
    let generation = current_reload_generation();
    let config = client.get_config_client();
    let _session = ServerTask(tokio::spawn(client.run_leader_session()));
    tokio::time::timeout(Duration::from_secs(20), async {
        while config.current_server_id() != old.id || get_gateway_instance_count() != 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("metadata must move to the other peer and deliver an update after the handshake budget");
    assert!(generation.is_cancelled());
}
