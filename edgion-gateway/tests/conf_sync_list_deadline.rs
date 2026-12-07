//! Exercise List body deadlines on one live HTTP/2 connection with independent metadata and resource streams.
use bytes::{BufMut, Bytes, BytesMut};
use edgion_common::conf_sync::proto::{ListResponse, ServerMetaEvent};
use edgion_gateway::conf_sync::conf_client::{current_reload_generation, ConfigSyncClient};
use edgion_gateway::ctx::{EdgionHttpContext, NormalizedHostname};
use edgion_gateway::routes::http::get_global_http_route_managers;
use edgion_gateway::runtime::create_gateway_handler;
use edgion_gateway::runtime::store::get_listener_gateway_info_store;
use edgion_resources::resources::gateway::ListenerPolicyDigest;
use edgion_resources::{ListenerKey, ResourceKind};
use h2::SendStream;
use prost::Message;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::timeout;

const LIST_BUDGET: Duration = Duration::from_secs(2);
const LISTENER: &str = "0.0.0.0:80/HTTP";

fn grpc_frame(message: impl Message) -> Bytes {
    let mut frame = BytesMut::with_capacity(5 + message.encoded_len());
    frame.put_u8(0);
    frame.put_u32(message.encoded_len().try_into().unwrap());
    message.encode(&mut frame).unwrap();
    frame.freeze()
}

fn finish(stream: &mut SendStream<Bytes>) {
    let mut trailers = http::HeaderMap::new();
    trailers.insert("grpc-status", "0".parse().unwrap());
    stream.send_trailers(trailers).unwrap();
}

fn accepted() -> serde_json::Value {
    json!({"type":"Accepted", "status":"True", "reason":"Accepted", "message":"",
        "lastTransitionTime":"2026-01-01T00:00:00Z"})
}

fn snapshot(name: &str, version: u64, count: usize) -> Bytes {
    let mut routes = Vec::new();
    for i in 0..count {
        routes.push(json!({
            "apiVersion":"gateway.networking.k8s.io/v1", "kind":"HTTPRoute",
            "metadata":{"name":format!("{name}-{i}"), "namespace":"test",
                "annotations":{"padding":if count > 1 { "x".repeat(64 * 1024) } else { String::new() }}},
            "spec":{"parentRefs":[{"name":"gateway"}], "resolvedListeners":[LISTENER],
                "resolvedStatusController":"edgion.io/gateway-controller",
                "hostnames":[format!("site-{i}.example")],
                "resolvedListenerGrants":[{"gatewayNamespace":"test","gatewayName":"gateway",
                    "listenerName":"http","listenerKey":LISTENER,"policyDigest":ListenerPolicyDigest::from_policy(None)}],
                "currentStatus":{"parents":[{"parentRef":{"name":"gateway"},"controllerName":"edgion.io/gateway-controller",
                    "conditions":[accepted()]}]},
                "rules":[{"matches":[{"path":{"type":"PathPrefix","value":"/"}}],
                    "backendRefs":[{"name":"backend","port":80}]}]}
        }));
    }
    let data = serde_json::to_vec(&routes).unwrap();
    grpc_frame(ListResponse {
        uncompressed_size: data.len() as u64,
        data: data.into(),
        sync_version: version,
        server_id: "peer".into(),
        ..Default::default()
    })
}

async fn assert_route(expected: &str) {
    let listener = ListenerKey(LISTENER.into());
    let manager = get_global_http_route_managers().get_or_create_listener_manager(&listener);
    let index = get_listener_gateway_info_store().get_index(&listener);
    let (mut caller, socket) = tokio::io::duplex(1024);
    caller
        .write_all(b"GET / HTTP/1.1\r\nHost: site-0.example\r\n\r\n")
        .await
        .unwrap();
    let mut session = pingora_proxy::Session::new_h1(Box::new(socket));
    assert!(session.read_request().await.unwrap());
    let mut ctx = EdgionHttpContext::default();
    ctx.request_info.normalized_current_path = "/".into();
    ctx.request_info.hostname = NormalizedHostname::new("site-0.example");
    let result = manager
        .load_route_table()
        .match_route(&mut session, &ctx, &index)
        .unwrap();
    assert_eq!(result.route_unit.resource_key, expected);
}

async fn next_rpc(calls: &mut mpsc::UnboundedReceiver<(String, SendStream<Bytes>)>, method: &str) -> SendStream<Bytes> {
    let (path, stream) = timeout(Duration::from_secs(15), calls.recv())
        .await
        .expect("RPC did not arrive")
        .unwrap();
    assert_eq!(path, format!("/conf_sync.ConfigSync/{method}"));
    stream
}

async fn assert_list_cancelled(stream: &mut SendStream<Bytes>) {
    let reason = timeout(
        LIST_BUDGET + Duration::from_secs(1),
        futures::future::poll_fn(|cx| stream.poll_reset(cx)),
    )
    .await
    .expect("Gateway must abandon the stalled List body")
    .unwrap();
    assert_eq!(reason, h2::Reason::CANCEL);
}

#[tokio::test]
async fn stalled_lists_retry_on_the_live_channel_and_preserve_routing() {
    let initial = snapshot("old", 1, 1);
    let mut replacement = snapshot("new", 2, 80);
    assert!(replacement.len() > 5 * 1024 * 1024);
    let gateway = serde_json::from_value(json!({
        "apiVersion":"gateway.networking.k8s.io/v1","kind":"Gateway","metadata":{"namespace":"test","name":"gateway"},
        "spec":{"gatewayClassName":"test","listeners":[{"name":"http","port":80,"protocol":"HTTP"}],
            "currentStatus":{"listeners":[{"name":"http","supportedKinds":[],"attachedRoutes":0,"conditions":[accepted()]}]}}
    })).unwrap();
    create_gateway_handler().full_set(&std::collections::HashMap::from([(
        "test/gateway".into(),
        Arc::new(gateway),
    )]));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (sender, mut calls) = mpsc::unbounded_channel();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut connection = h2::server::handshake(socket).await.unwrap();
        while let Some(request) = connection.accept().await {
            let (request, mut response) = request.unwrap();
            let headers = http::Response::builder()
                .header("content-type", "application/grpc")
                .body(())
                .unwrap();
            let stream = response.send_response(headers, false).unwrap();
            sender.send((request.uri().path().to_owned(), stream)).unwrap();
        }
    });
    let security = serde_json::from_value(json!({"certs":[{"name":"test","skip_tls":true}]})).unwrap();
    let client = Arc::new(
        ConfigSyncClient::new(vec![address], "test".into(), Duration::from_secs(10), &security)
            .await
            .unwrap(),
    );
    let generation = current_reload_generation();
    let session = tokio::spawn(client.clone().run_leader_session());
    let mut meta = next_rpc(&mut calls, "WatchServerMeta").await;
    let send_meta = |stream: &mut SendStream<Bytes>, count| {
        stream
            .send_data(
                grpc_frame(ServerMetaEvent {
                    server_id: "peer".into(),
                    gateway_instance_count: count,
                    timestamp: 0,
                }),
                false,
            )
            .unwrap();
    };
    send_meta(&mut meta, 1);
    let config = client.get_config_client();
    let routes = config.get_dyn_cache(ResourceKind::HTTPRoute).unwrap();
    routes.start_watch_dyn(LIST_BUDGET).await.unwrap();

    let mut stalled = next_rpc(&mut calls, "List").await;
    assert_list_cancelled(&mut stalled).await;
    assert!(!routes.is_ready());
    let mut retry = next_rpc(&mut calls, "List").await;
    retry.send_data(initial, false).unwrap();
    finish(&mut retry);
    let mut watch = next_rpc(&mut calls, "Watch").await;
    assert_route("test/old-0").await;
    // An established resource Watch can stay quiet longer than a complete List.
    assert!(timeout(
        LIST_BUDGET + Duration::from_millis(100),
        futures::future::poll_fn(|cx| watch.poll_reset(cx))
    )
    .await
    .is_err());
    finish(&mut watch);

    let mut stalled = next_rpc(&mut calls, "List").await;
    stalled.send_data(replacement.slice(..5), false).unwrap();
    send_meta(&mut meta, 7);
    timeout(LIST_BUDGET, async {
        while edgion_resources::rate_limit_local_config::get_gateway_instance_count() != 7 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("metadata must remain responsive while List is stalled");
    assert_list_cancelled(&mut stalled).await;
    assert!(routes.is_ready());
    assert_route("test/old-0").await;
    let mut retry = next_rpc(&mut calls, "List").await;
    retry.send_data(replacement.split_to(128 * 1024), false).unwrap();
    assert_route("test/old-0").await;
    retry.send_data(replacement, false).unwrap();
    finish(&mut retry);
    let _watch = next_rpc(&mut calls, "Watch").await;
    assert_route("test/new-0").await;
    assert_eq!(routes.len_dyn(), 80);
    assert!(Arc::ptr_eq(&current_reload_generation(), &generation));
    session.abort();
    server.abort();
}
