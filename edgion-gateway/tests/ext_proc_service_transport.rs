//! ExtProc transport integration through the compiled Gateway request and response filters.
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};

use edgion_common::ext_proc::proto::{
    external_processor_server::{ExternalProcessor, ExternalProcessorServer},
    processing_request, processing_response, CommonResponse, HeaderMutation, HeaderValue, HeaderValueOption,
    HeadersResponse, ProcessingRequest, ProcessingResponse,
};
use edgion_gateway::{
    backends::discovery::get_service_discovery_coordinator,
    ctx::EdgionHttpContext,
    plugins::http::{compile_plugins, CompiledPlugins},
};
use futures::{StreamExt, TryStreamExt};
use parking_lot::Mutex;
use pingora_http::ResponseHeader;
use pingora_proxy::Session;
use serde_json::{json, Value};
use tokio::{io::AsyncWriteExt, sync::oneshot};
use tonic::transport::{server::TcpIncoming, Server};
use tower::util::MapRequestLayer;

const SERVICE_PORT: u16 = 9000;

#[derive(Clone, Default)]
struct Processor {
    peers: Arc<Mutex<Vec<SocketAddr>>>,
}

#[tonic::async_trait]
impl ExternalProcessor for Processor {
    type ProcessStream = futures::stream::BoxStream<'static, Result<ProcessingResponse, tonic::Status>>;

    async fn process(
        &self,
        request: tonic::Request<tonic::Streaming<ProcessingRequest>>,
    ) -> Result<tonic::Response<Self::ProcessStream>, tonic::Status> {
        let peer = request.remote_addr().expect("TCP peer");
        let peers = self.peers.clone();
        let responses = request.into_inner().map_ok(move |message| {
            peers.lock().push(peer);
            let verdict = HeadersResponse {
                response: Some(CommonResponse {
                    header_mutation: Some(HeaderMutation {
                        set_headers: vec![HeaderValueOption {
                            header: Some(HeaderValue {
                                key: "x-processor".into(),
                                value: peer.to_string(),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            };
            let response = match message.request.unwrap() {
                processing_request::Request::RequestHeaders(_) => {
                    processing_response::Response::RequestHeaders(verdict)
                }
                processing_request::Request::ResponseHeaders(_) => {
                    processing_response::Response::ResponseHeaders(verdict)
                }
                _ => panic!("unexpected phase"),
            };
            ProcessingResponse {
                response: Some(response),
                ..Default::default()
            }
        });
        Ok(tonic::Response::new(responses.boxed()))
    }
}

fn check_origin(req: &http::Request<tonic::body::Body>, scheme: &str, service: &str) {
    assert_eq!(req.uri().scheme_str(), Some(scheme));
    assert_eq!(
        req.uri().authority().unwrap().as_str(),
        format!("{service}.default.svc:{SERVICE_PORT}")
    );
}
struct RunningProcessor {
    addr: SocketAddr,
    processor: Processor,
    shutdown: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<()>,
}

impl RunningProcessor {
    fn start(name: &'static str, port: u16) -> Self {
        let incoming = TcpIncoming::bind(([127, 0, 0, 1], port).into()).unwrap();
        let addr = incoming.local_addr().unwrap();
        let processor = Processor::default();
        let service = ExternalProcessorServer::new(processor.clone());
        let (shutdown, stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            Server::builder()
                .layer(MapRequestLayer::new(move |req| {
                    check_origin(&req, "http", name);
                    req
                }))
                .add_service(service)
                .serve_with_incoming_shutdown(incoming, async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        Self {
            addr,
            processor,
            shutdown,
            server,
        }
    }

    async fn stop(self) {
        self.shutdown.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.server)
            .await
            .unwrap()
            .unwrap();
    }
}

fn publish_service(name: &str) {
    let service = serde_json::from_value(json!({
        "metadata":{"namespace":"default","name":name,"uid":"extproc-service"},
        "spec":{"ports":[{"name":"grpc","port":SERVICE_PORT,"targetPort":"processor","protocol":"TCP"}]}
    }))
    .unwrap();
    get_service_discovery_coordinator().update_services(
        HashMap::from([(format!("default/{name}"), Arc::new(service))]),
        Default::default(),
        Default::default(),
    );
}

fn publish_endpoint(name: &str, addr: SocketAddr, ready: bool) {
    let slice_name = format!("{name}-{}", addr.port());
    let slice = serde_json::from_value(json!({
        "metadata":{"namespace":"default","name":slice_name,"uid":slice_name,"labels":{"kubernetes.io/service-name":name}},
        "addressType":"IPv4",
        "ports":[{"name":"grpc","port":addr.port(),"protocol":"TCP"}],
        "endpoints":[{"addresses":[addr.ip().to_string()],"conditions":{"ready":ready}}]
    })).unwrap();
    get_service_discovery_coordinator().update_endpoint_slices(
        Default::default(),
        HashMap::from([(format!("default/{slice_name}"), Arc::new(slice))]),
        Default::default(),
    );
}

fn compile(name: &str, tls: Value) -> Arc<CompiledPlugins> {
    edgion_common::test_mode::init_integration_testing_mode(true);
    let owner = serde_json::from_value(json!({
        "metadata":{"name":"test","namespace":"default"},
        "spec":{"requestPlugins":[{"type":"ExtProc","config":{
            "grpcService":{"serviceRef":{"name":name,"port":SERVICE_PORT},"tls":tls,"timeoutMs":2000},
            "processingMode":{"requestHeaderMode":"SEND","responseHeaderMode":"SEND"}
        }}]}
    }))
    .unwrap();
    let plugins = compile_plugins(&owner);
    assert!(plugins.is_activatable, "{:?}", plugins.preparse_errors);
    plugins
}

async fn request(plugins: &CompiledPlugins) -> (Session, EdgionHttpContext) {
    let (mut writer, reader) = tokio::io::duplex(8192);
    writer
        .write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .await
        .unwrap();
    let mut session = Session::new_h1(Box::new(reader));
    assert!(session.read_request().await.unwrap());
    let mut ctx = EdgionHttpContext::default();
    plugins.plugin_runtime.run_request_plugins(&mut session, &mut ctx).await;
    (session, ctx)
}

async fn finish(plugins: &CompiledPlugins, (mut session, mut ctx): (Session, EdgionHttpContext)) {
    assert!(session.response_written().is_none());
    let expected_peer = session.req_header().headers.get("x-processor").unwrap().clone();
    let mut response = ResponseHeader::build(200, None).unwrap();
    plugins
        .plugin_runtime
        .run_upstream_response_plugins_async(&mut session, &mut ctx, &mut response)
        .await;
    assert_eq!(response.headers.get("x-processor"), Some(&expected_peer));
}

async fn assert_unavailable(plugins: &CompiledPlugins) {
    let (session, _) = request(plugins).await;
    assert_eq!(session.response_written().unwrap().status.as_u16(), 500);
}

#[tokio::test]
async fn assigns_new_streams_to_ready_pods_and_keeps_existing_streams() {
    const NAME: &str = "extproc-rr";
    let mut servers = [RunningProcessor::start(NAME, 0), RunningProcessor::start(NAME, 0)];
    servers.sort_by_key(|server| server.addr);
    let [first, second] = servers;
    publish_service(NAME);
    let plugins = compile(NAME, json!({}));
    assert_unavailable(&plugins).await;
    publish_endpoint(NAME, first.addr, true);
    publish_endpoint(NAME, second.addr, true);
    let held = request(&plugins).await;
    finish(&plugins, request(&plugins).await).await;
    assert_eq!(first.processor.peers.lock().len(), 1);
    assert_eq!(second.processor.peers.lock().len(), 2);

    publish_endpoint(NAME, first.addr, false);
    finish(&plugins, request(&plugins).await).await;
    finish(&plugins, held).await;
    assert_eq!(first.processor.peers.lock().len(), 2);
    {
        let peers = second.processor.peers.lock();
        assert_eq!(peers.len(), 4);
        assert!(peers.iter().all(|peer| *peer == peers[0]));
    }

    let port = second.addr.port();
    second.stop().await;
    let replacement = RunningProcessor::start(NAME, port);
    finish(&plugins, request(&plugins).await).await;
    assert_eq!(replacement.processor.peers.lock().len(), 2);
    publish_endpoint(NAME, replacement.addr, false);
    assert_unavailable(&plugins).await;
    first.stop().await;
    replacement.stop().await;
}

#[tokio::test]
async fn tls_origin_and_identity_follow_the_service_while_dialing_the_pod() {
    const NAME: &str = "extproc-tls";
    const TLS_NAME: &str = "extproc-tls.default.svc";
    let _ = rustls::crypto::ring::default_provider().install_default();
    publish_service(NAME);
    for cert_name in [TLS_NAME, "unrelated.default.svc"] {
        let cert = rcgen::generate_simple_self_signed(vec![cert_name.to_owned()]).unwrap();
        let plugins = compile(
            NAME,
            json!({
                "enabled": true, "verify": true,
                "validation": {"caCertificateRefs": [{"kind":"Secret", "name":"processor-ca"}]},
                "resolvedCaCertificates": [{
                    "metadata":{"name":"processor-ca","namespace":"default"},
                    "data":{"ca.crt": k8s_openapi::ByteString(cert.cert.pem().into_bytes())}
                }]
            }),
        );
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let mut server_tls = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key.into())
            .unwrap();
        server_tls.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_tls));
        let incoming = TcpIncoming::bind(([127, 0, 0, 1], 0).into()).unwrap();
        let addr = incoming.local_addr().unwrap();
        publish_endpoint(NAME, addr, true);
        let incoming = incoming.and_then(move |tcp| {
            let acceptor = acceptor.clone();
            async move {
                let tls = acceptor.accept(tcp).await?;
                assert_eq!(tls.get_ref().1.server_name(), Some(TLS_NAME));
                Ok(tls)
            }
        });
        let processor = Processor::default();
        let service = ExternalProcessorServer::new(processor.clone());
        let server = tokio::spawn(async move {
            Server::builder()
                .layer(MapRequestLayer::new(|req| {
                    check_origin(&req, "https", NAME);
                    req
                }))
                .add_service(service)
                .serve_with_incoming(incoming)
                .await
                .unwrap();
        });

        if cert_name == TLS_NAME {
            finish(&plugins, request(&plugins).await).await;
            assert_eq!(processor.peers.lock().len(), 2);
        } else {
            assert_unavailable(&plugins).await;
            assert!(processor.peers.lock().is_empty());
        }
        publish_endpoint(NAME, addr, false);
        server.abort();
        let _ = server.await;
    }
}
