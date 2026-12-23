//! The shared Admin API cannot pause a List or fail one RPC on a live channel.
//! This isolated peer drives the production sync client and one TCP ServerApp
//! on ephemeral sockets without starting another Controller or Gateway process.
//! The Controller's private snapshot-fill race is covered in its unit tests.

use edgion_common::conf_sync::proto::config_sync_server::{ConfigSync, ConfigSyncServer};
use edgion_common::conf_sync::proto::*;
use edgion_gateway::backends::get_service_discovery_coordinator;
use edgion_gateway::conf_sync::conf_client::{current_reload_generation, ConfigSyncClient};
use edgion_gateway::config::{
    bind_gateway_config, edgion_gateway::create_edgion_gateway_config_handler,
    gateway_class::create_gateway_class_handler,
};
use edgion_gateway::routes::tcp::{get_global_tcp_route_managers, EdgionTcpProxy};
use edgion_gateway::runtime::server::downstream_connections::ConnectionCounter;
use edgion_gateway::runtime::store::get_listener_gateway_info_store;
use edgion_resources::constants::annotations::edgion::LOCAL_BIND_IP;
use edgion_resources::{ListenerKey, ResourceKind};
use pingora_core::{apps::ServerApp, connectors::TransportConnector, protocols::l4};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status};

const BUDGET: Duration = Duration::from_secs(15);
const CONTROLLER: &str = "edgion.io/gateway-controller";

type StreamSender<T> = mpsc::Sender<Result<T, Status>>;
type ListReply = oneshot::Sender<Result<(u64, Value), Status>>;

enum Call {
    List(ListReply),
    Watch(WatchRequest, StreamSender<WatchResponse>),
}

struct Peer {
    leader: watch::Receiver<&'static str>,
    meta: mpsc::UnboundedSender<StreamSender<ServerMetaEvent>>,
    gateway: mpsc::UnboundedSender<Call>,
    route: mpsc::UnboundedSender<Call>,
}

impl Peer {
    fn calls(&self, kind: &str) -> &mpsc::UnboundedSender<Call> {
        match kind {
            "Gateway" => &self.gateway,
            "TCPRoute" => &self.route,
            _ => panic!("unexpected subscription to {kind}"),
        }
    }
}

#[tonic::async_trait]
impl ConfigSync for Peer {
    async fn get_server_info(&self, _: Request<ServerInfoRequest>) -> Result<Response<ServerInfoResponse>, Status> {
        Ok(Response::new(ServerInfoResponse {
            server_id: self.leader.borrow().to_string(),
            supported_kinds: vec!["Gateway".into(), "TCPRoute".into()],
        }))
    }

    type WatchServerMetaStream = ReceiverStream<Result<ServerMetaEvent, Status>>;
    async fn watch_server_meta(
        &self,
        _: Request<WatchServerMetaRequest>,
    ) -> Result<Response<Self::WatchServerMetaStream>, Status> {
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(Ok(ServerMetaEvent {
            server_id: self.leader.borrow().to_string(),
            gateway_instance_count: 1,
            timestamp: 0,
        }))
        .unwrap();
        self.meta.send(tx).unwrap();
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn list(&self, request: Request<ListRequest>) -> Result<Response<ListResponse>, Status> {
        let server_id = self.leader.borrow().to_string();
        let (tx, rx) = oneshot::channel();
        self.calls(&request.get_ref().kind).send(Call::List(tx)).unwrap();
        let (sync_version, snapshot) = rx.await.map_err(|_| Status::cancelled("List cancelled"))??;
        let data = serde_json::to_vec(&snapshot).unwrap();
        Ok(Response::new(ListResponse {
            sync_version,
            server_id,
            uncompressed_size: data.len() as u64,
            data: data.into(),
            ..Default::default()
        }))
    }

    type WatchStream = ReceiverStream<Result<WatchResponse, Status>>;
    async fn watch(&self, request: Request<WatchRequest>) -> Result<Response<Self::WatchStream>, Status> {
        let request = request.into_inner();
        let (tx, rx) = mpsc::channel(1);
        self.calls(&request.kind).send(Call::Watch(request, tx)).unwrap();
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

async fn next<T>(calls: &mut mpsc::UnboundedReceiver<T>) -> T {
    timeout(BUDGET, calls.recv()).await.expect("missing RPC").unwrap()
}

async fn pending_list(calls: &mut mpsc::UnboundedReceiver<Call>) -> ListReply {
    let Call::List(reply) = next(calls).await else {
        panic!("expected List")
    };
    reply
}

// Watch starting at the returned version proves the entire List was applied.
async fn publish(
    calls: &mut mpsc::UnboundedReceiver<Call>,
    reply: ListReply,
    id: &str,
    version: u64,
    snapshot: Value,
) -> StreamSender<WatchResponse> {
    reply.send(Ok((version, snapshot))).unwrap();
    let Call::Watch(request, stream) = next(calls).await else {
        panic!("expected Watch")
    };
    assert_eq!(request.expected_server_id, id);
    assert_eq!(request.from_version, version);
    stream
}

fn publish_configs(allow_loopback: bool) {
    let configs = [("tcp", allow_loopback), ("other", true)].map(|(name, allow)| {
        let config = serde_json::from_value(json!({
            "metadata":{"name":name}, "spec":{"securityProtect":{"allowLoopbackUpstream":allow}}
        }))
        .unwrap();
        (name.to_owned(), Arc::new(config))
    });
    create_edgion_gateway_config_handler().full_set(&HashMap::from(configs));
}

fn publish_class(target: &str) {
    let class = serde_json::from_value(json!({
        "metadata":{"name":"tcp"}, "spec":{"controllerName":CONTROLLER,
            "parametersRef":{"group":"edgion.io","kind":"EdgionGatewayConfig","name":target}}
    }))
    .unwrap();
    create_gateway_class_handler().full_set(&HashMap::from([("tcp".into(), Arc::new(class))]));
}

fn configure_backends(backends: [(&str, &TcpListener); 2]) {
    let mut services = HashMap::new();
    let mut slices = HashMap::new();
    for (name, listener) in backends {
        let port = listener.local_addr().unwrap().port();
        let service = serde_json::from_value(json!({
            "metadata":{"namespace":"test","name":name},
            "spec":{"ports":[{"port":port,"targetPort":port,"protocol":"TCP"}]}
        }))
        .unwrap();
        let slice = serde_json::from_value(json!({
            "metadata":{"namespace":"test","name":name,"labels":{"kubernetes.io/service-name":name}},
            "addressType":"IPv4", "ports":[{"port":port,"protocol":"TCP"}],
            "endpoints":[{"addresses":["127.0.0.1"],"conditions":{"ready":true}}]
        }))
        .unwrap();
        services.insert(format!("test/{name}"), Arc::new(service));
        slices.insert(format!("test/{name}"), Arc::new(slice));
    }
    let discovery = get_service_discovery_coordinator();
    discovery.replace_services(&services);
    discovery.replace_endpoint_slices(&slices);
}

async fn exchange(listener: &TcpListener, proxy: &Arc<EdgionTcpProxy>, backend: Option<&TcpListener>, bytes: &[u8]) {
    timeout(Duration::from_secs(3), async {
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        client.write_all(bytes).await.unwrap();
        let (_tx, shutdown) = watch::channel(false);
        let process = proxy.process_new(Box::new(l4::stream::Stream::from(socket)), &shutdown);
        let traffic = async {
            if let Some(backend) = backend {
                let (mut upstream, _) = backend.accept().await.unwrap();
                let mut buf = vec![0; bytes.len()];
                upstream.read_exact(&mut buf).await.unwrap();
                assert_eq!(buf, bytes);
                upstream.write_all(&buf).await.unwrap();
                buf.fill(0);
                client.read_exact(&mut buf).await.unwrap();
                assert_eq!(buf, bytes);
            } else {
                match client.read(&mut [0]).await {
                    Ok(0) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                    result => panic!("expected downstream closure, got {result:?}"),
                }
            }
            drop(client);
        };
        tokio::join!(process, traffic);
    })
    .await
    .expect("TCP exchange did not finish on the expected destination");
}

#[tokio::test]
async fn original_tcp_listener_survives_failed_relist_and_leader_handoff() {
    let rpc = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = rpc.local_addr().unwrap().to_string();
    let (leader, current) = watch::channel("initial");
    let (meta, mut sessions) = mpsc::unbounded_channel();
    let (gateway, mut gateways) = mpsc::unbounded_channel();
    let (route, mut routes) = mpsc::unbounded_channel();
    let peer = Peer {
        leader: current,
        meta,
        gateway,
        route,
    };
    let server = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(ConfigSyncServer::new(peer))
            .serve_with_incoming(TcpListenerStream::new(rpc)),
    );
    let security = serde_json::from_value(json!({"certs":[{"name":"test","skip_tls":true}]})).unwrap();
    let client = Arc::new(
        ConfigSyncClient::new(vec![address], "test".into(), BUDGET, &security)
            .await
            .unwrap(),
    );
    let session = tokio::spawn(client.clone().run_leader_session());
    let initial = next(&mut sessions).await;
    let config = client.get_config_client();
    let gateway_cache = config.get_dyn_cache(ResourceKind::Gateway).unwrap();
    let route_cache = config.get_dyn_cache(ResourceKind::TCPRoute).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    publish_configs(true);
    publish_class("tcp");
    configure_backends([("first", &first), ("second", &second)]);
    let addr = listener.local_addr().unwrap();
    let key = ListenerKey::new(addr, "TCP");
    let accepted = json!({"type":"Accepted","status":"True","reason":"Accepted","message":"",
        "lastTransitionTime":"2026-01-01T00:00:00Z"});
    let snapshot = json!([{
        "apiVersion":"gateway.networking.k8s.io/v1","kind":"Gateway",
        "metadata":{"namespace":"test","name":"gateway","annotations":{(LOCAL_BIND_IP):addr.ip().to_string()}},
        "spec":{"gatewayClassName":"tcp","listeners":[{"name":"tcp","port":addr.port(),"protocol":"TCP"}],
            "currentStatus":{"listeners":[{"name":"tcp","supportedKinds":[{"kind":"TCPRoute"}],
                "attachedRoutes":0,"conditions":[accepted]}]}}
    }]);
    let route_to = |name: &str, backend: &TcpListener| {
        let parent = json!({"name":"gateway","sectionName":"tcp"});
        json!([{
            "apiVersion":"gateway.networking.k8s.io/v1","kind":"TCPRoute",
            "metadata":{"namespace":"test","name":"route"},
            "spec":{"parentRefs":[parent],"resolvedListeners":[key],"resolvedStatusController":CONTROLLER,
                "resolvedListenerAttachments":[{"gatewayNamespace":"test","gatewayName":"gateway",
                    "listenerName":"tcp","listenerKey":key}],
                "currentStatus":{"parents":[{"parentRef":parent,"controllerName":CONTROLLER,"conditions":[accepted]}]},
                "rules":[{"backendRefs":[{"name":name,"port":backend.local_addr().unwrap().port()}]}]}
        }])
    };

    gateway_cache.start_watch_dyn(BUDGET).await.unwrap();
    let list = pending_list(&mut gateways).await;
    let watch = publish(&mut gateways, list, "initial", 4, snapshot.clone()).await;
    let managers = get_global_tcp_route_managers();
    let proxy = Arc::new(EdgionTcpProxy {
        listener_key: key.clone(),
        listener_port: addr.port(),
        tcp_route_manager: managers.get_or_create_listener_manager(&key),
        connector: TransportConnector::new(None),
        egc: bind_gateway_config(Some("tcp")),
        route_connections: Arc::new(ConnectionCounter::unlimited()),
    });
    exchange(&listener, &proxy, None, b"no route").await;

    // Keep metadata healthy until the client has processed the failed List.
    let generation = current_reload_generation();
    drop(watch);
    pending_list(&mut gateways)
        .await
        .send(Err(Status::unavailable("retired")))
        .unwrap();
    let _retry = pending_list(&mut gateways).await;
    assert!(Arc::ptr_eq(&current_reload_generation(), &generation));
    assert!(gateway_cache.is_ready());
    assert_eq!(gateway_cache.observation().server_id.as_deref(), Some("initial"));
    assert_eq!(gateway_cache.observation().applied_version, Some(4));
    assert_eq!(gateway_cache.len_dyn(), 1);
    assert!(get_listener_gateway_info_store()
        .get_index(&key)
        .get("test/gateway", "tcp")
        .is_some());
    assert_eq!(managers.stats().listener_count, 1);

    // A clean metadata EOF makes the client probe and install a new channel.
    leader.send("a").unwrap();
    drop(initial);
    let a = next(&mut sessions).await;
    let list = pending_list(&mut gateways).await;
    assert!(generation.is_cancelled());
    let _gateway_a = publish(&mut gateways, list, "a", 1, snapshot.clone()).await;
    route_cache.start_watch_dyn(BUDGET).await.unwrap();
    let list = pending_list(&mut routes).await;
    let _route_a = publish(&mut routes, list, "a", 1, route_to("first", &first)).await;
    exchange(&listener, &proxy, Some(&first), b"added after relist").await;

    leader.send("b").unwrap();
    drop(a);
    let _b = next(&mut sessions).await;
    let gateway_b = pending_list(&mut gateways).await;
    let route_b = pending_list(&mut routes).await;
    assert!(gateway_cache.is_ready() && route_cache.is_ready());
    assert_eq!(gateway_cache.observation().server_id.as_deref(), Some("a"));
    exchange(&listener, &proxy, Some(&first), b"both lists pending").await;
    let gateway_watch = publish(&mut gateways, gateway_b, "b", 1, snapshot).await;
    exchange(&listener, &proxy, Some(&first), b"route pending").await;
    let route_watch = publish(&mut routes, route_b, "b", 1, route_to("second", &second)).await;
    exchange(&listener, &proxy, Some(&second), b"new destination").await;

    // The class can change without a Gateway or TCPRoute event. Even a
    // valid target allowing the same backend cannot replace the bound EGC.
    publish_class("other");
    exchange(&listener, &proxy, None, b"different target").await;
    publish_class("missing");
    exchange(&listener, &proxy, None, b"unavailable target").await;
    publish_class("tcp");
    exchange(&listener, &proxy, Some(&second), b"original target").await;
    publish_configs(false);
    exchange(&listener, &proxy, None, b"loopback denied").await;
    publish_configs(true);
    exchange(&listener, &proxy, Some(&second), b"loopback restored").await;

    // A real empty Gateway List must revoke admission before the stale route is removed.
    drop(gateway_watch);
    let list = pending_list(&mut gateways).await;
    let _empty_gateway = publish(&mut gateways, list, "b", 2, json!([])).await;
    assert_eq!(gateway_cache.len_dyn(), 0);
    assert_eq!(managers.stats().route_cache, 1);
    assert!(proxy.tcp_route_manager.load_route_table().match_route().is_none());
    exchange(&listener, &proxy, None, b"withdrawn").await;
    drop(route_watch);
    let list = pending_list(&mut routes).await;
    let _empty_route = publish(&mut routes, list, "b", 2, json!([])).await;
    let stats = managers.stats();
    assert_eq!(stats.route_cache, 0);
    assert_eq!(stats.listener_count, 0);
    assert_eq!(stats.total_routes_in_tables, 0);
    assert_eq!(proxy.tcp_route_manager.load_route_table().route_count(), 0);
    session.abort();
    server.abort();
}
