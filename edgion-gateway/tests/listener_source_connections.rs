//! Exercise the fork's accepted-stream permit through real PROXY and TLS
//! failures. Owning the listener runtime lets this test stop it mid-handshake
//! and probe the very same filter afterwards, without a second product process.
#![cfg(all(unix, feature = "boringssl"))]

use async_trait::async_trait;
use boring::ssl::{SslAcceptor, SslMethod};
use edgion_gateway::plugins::stream::{create_stream_plugin_handler, StreamPluginConnectionFilter};
use edgion_gateway::runtime::server::downstream_connections::{ConnectionCounter, ListenerAdmissionFilter};
use edgion_gateway::runtime::server::proxy_protocol_policy::ProxyProtocolPolicyRuntime;
use edgion_resources::constants::annotations::edgion::{EDGION_STREAM_PLUGINS, LOCAL_BIND_IP};
use edgion_resources::{Gateway, ListenerKey};
use pingora_core::apps::ServerApp;
use pingora_core::listeners::{ConnectionAdmission, ConnectionFilter, PreTlsProcess, TcpSocketOptions};
use pingora_core::protocols::{l4::stream::Stream as L4Stream, Stream};
use pingora_core::server::ShutdownWatch;
use pingora_core::services::{listening::Service, Service as _};
use serde_json::json;
use std::collections::HashMap;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

#[derive(Clone, Default)]
struct Probe {
    reached_tls: Arc<AtomicUsize>,
    reached_app: Arc<AtomicUsize>,
}

#[async_trait]
impl PreTlsProcess for Probe {
    async fn process(&self, _: &mut L4Stream) -> pingora_core::Result<()> {
        self.reached_tls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[async_trait]
impl ServerApp for Probe {
    async fn process_new(self: &Arc<Self>, _: Stream, _: &ShutdownWatch) -> Option<Stream> {
        self.reached_app.fetch_add(1, Ordering::Relaxed);
        None
    }
}

async fn wait_for_count(counter: &ConnectionCounter, expected: u64) {
    timeout(Duration::from_secs(3), async {
        while counter.active() != expected {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {expected} active connections, got {}", counter.active()));
}

#[test]
fn source_slot_released_on_proxy_failure_tls_failure_and_shutdown() {
    let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = reservation.local_addr().unwrap();
    let mut gateway: Gateway = serde_json::from_value(json!({
        "metadata": {"namespace":"test", "name":"gateway", "uid":"test-gateway", "generation":1,
            "annotations": {(LOCAL_BIND_IP):address.ip().to_string(), (EDGION_STREAM_PLUGINS):"limit"}},
        "spec":{"gatewayClassName":"test-class","listeners":[
            {"name":"web","port":address.port(),"protocol":"HTTPS","tls":{"mode":"Terminate"}}
        ]}
    }))
    .unwrap();
    gateway.spec.current_status = Some(
        serde_json::from_value(json!({
            "listeners":[{"name":"web","attachedRoutes":0,"supportedKinds":[],"conditions":[{
                "type":"Programmed","status":"True","observedGeneration":1,
                "reason":"Programmed","message":"Listener is programmed","lastTransitionTime":"2026-10-13T00:00:00Z"
            }]}]
        }))
        .unwrap(),
    );
    let class = serde_json::from_value(json!({
        "metadata":{"name":"test-class"},"spec":{"controllerName":"edgion.io/gateway-controller"}
    }))
    .unwrap();
    let limit = serde_json::from_value(json!({
        "metadata":{"namespace":"test","name":"limit"},
        "spec":{"plugins":[{"type":"ConnectionLimit","config":{"perSourceIp":{"maxConnections":1}}}]}
    }))
    .unwrap();
    edgion_gateway::config::create_gateway_class_handler()
        .full_set(&HashMap::from([("test-class".into(), Arc::new(class))]));
    create_stream_plugin_handler().full_set(&HashMap::from([("test/limit".into(), Arc::new(limit))]));
    edgion_gateway::runtime::create_gateway_handler()
        .full_set(&HashMap::from([("test/gateway".into(), Arc::new(gateway))]));

    let global = Arc::new(ConnectionCounter::unlimited());
    let filter = Arc::new(ListenerAdmissionFilter::for_listener(
        Arc::new(ProxyProtocolPolicyRuntime::new()),
        global.clone(),
        StreamPluginConnectionFilter::new(ListenerKey::new(address, "HTTPS"), address.port()),
    ));
    let probe = Probe::default();
    let mut service = Service::new("source-limit".into(), probe.clone());
    service.set_connection_filter(filter.clone());
    service.endpoints().set_pre_tls_callback(Arc::new(probe.clone()));
    let mut options = TcpSocketOptions::default();
    options.proxy_protocol = true;
    service.add_tls_with_settings(
        &address.to_string(),
        Some(options),
        SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap().into(),
    );
    drop(reservation);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let held = runtime.block_on(async {
        let (shutdown, watch) = watch::channel(false);
        let task = tokio::spawn(async move { service.start_service(None, watch, 1).await });
        let mut client = timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(client) = TcpStream::connect(address).await {
                    break client;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        for (attempt, bytes) in [
            b"invalid proxy header\r\n".as_slice(),
            b"PROXY TCP4 192.0.2.1 192.0.2.2 2000 443\r\ninvalid tls record",
        ]
        .into_iter()
        .enumerate()
        {
            wait_for_count(&global, 1).await;
            assert!(matches!(
                filter.admit(Some(&address)).await,
                ConnectionAdmission::Reject
            ));
            client.write_all(bytes).await.unwrap();
            wait_for_count(&global, 0).await;
            assert_eq!(probe.reached_tls.load(Ordering::Relaxed), attempt);
            assert_eq!(probe.reached_app.load(Ordering::Relaxed), 0);
            client = TcpStream::connect(address).await.unwrap();
        }
        // Leave the final client open. Only runtime teardown can cancel the
        // pending PROXY read and release the stream's permit.
        wait_for_count(&global, 1).await;
        assert!(matches!(
            filter.admit(Some(&address)).await,
            ConnectionAdmission::Reject
        ));
        shutdown.send(true).unwrap();
        timeout(Duration::from_secs(3), task).await.unwrap().unwrap();
        client
    });
    drop(runtime);
    assert_eq!(global.active(), 0);
    assert!(matches!(
        futures::executor::block_on(filter.admit(Some(&address))),
        ConnectionAdmission::Accept(Some(_))
    ));
    assert_eq!(global.active(), 0);
    drop(held);
}
