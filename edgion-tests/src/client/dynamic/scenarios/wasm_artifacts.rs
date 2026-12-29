//! Exercise the same route, admin transport and policy views as the ownership fixture.
use crate::dynamic::ScenarioCtx;
use anyhow::{ensure, Context, Result};
use axum::{http::StatusCode, routing::get, Router};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

const NS: &str = "edgion-default";
const PLUGIN: &str = "wasm-runtime-a";
const A: &str = "wasm-artifact-a";
const B: &str = "wasm-artifact-b";
const GUEST: &[u8] = include_bytes!("../../../../wasm/artifacts/header_demo.wasm");

async fn apply(ctx: &ScenarioCtx, kind: &str, name: &str, spec: Value) -> Result<()> {
    let resource = json!({"apiVersion":"edgion.io/v1","kind":kind,"metadata":{"name":name,"namespace":NS},"spec":spec});
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    crate::dynamic::apply::apply_yaml_documents(&client, &ctx.scenario_dir(), &serde_saphyr::to_string(&resource)?)
        .await
}
async fn plugin(ctx: &ScenarioCtx, names: &[&str], open: bool) -> Result<()> {
    let refs: Vec<_> = names.iter().map(|n| json!({"name":n})).collect();
    apply(
        ctx,
        "EdgionPlugins",
        PLUGIN,
        json!({"requestPlugins":[{"type":"Wasm","config":{
            "artifactRefs":refs,"response":{"headers":true,"body":true},"timeoutMs":1000,"failOpen":open
        }}]}),
    )
    .await
}
async fn remove(ctx: &ScenarioCtx, name: &str) -> Result<()> {
    let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
    let response = client.delete("EdgionConfigData", Some(NS), name).await?;
    ensure!(response.status().is_success(), "delete {name}: {}", response.status());
    Ok(())
}
fn status_request(ctx: &ScenarioCtx, kind: &str, name: &str) -> reqwest::RequestBuilder {
    ctx.test_ctx
        .http_client
        .get(format!(
            "{}/api/v1/wasm/status?kind={kind}&namespace={NS}&name={name}",
            ctx.gateway_url.trim_end_matches('/')
        ))
        .timeout(Duration::from_secs(3))
}
async fn wait(ctx: &ScenarioCtx, name: &str, predicate: impl Fn(&Value) -> bool) -> Result<()> {
    let kind = if name == PLUGIN { "plugin" } else { "artifact" };
    let token = std::env::var("EDGION_GATEWAY_ADMIN_TOKEN")
        .ok()
        .or(ctx.test_ctx.admin_token.clone())
        .context("gateway token")?;
    let until = tokio::time::Instant::now() + Duration::from_secs(55);
    loop {
        let value: Value = status_request(ctx, kind, name)
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            !value.to_string().contains("signed-path"),
            "artifact status exposed source"
        );
        if predicate(&value) {
            return Ok(());
        }
        ensure!(
            tokio::time::Instant::now() < until,
            "timed out waiting for {name}: {value}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}
async fn selected(ctx: &ScenarioCtx, names: &[&str], current: Option<&str>) -> Result<()> {
    let keys: Vec<_> = names.iter().map(|n| format!("{NS}/{n}")).collect();
    let expected = json!(current.map(|n| format!("{NS}/{n}")));
    wait(ctx, PLUGIN, |status| {
        status["views"].as_array().is_some_and(|views| {
            !views.is_empty()
                && views.iter().all(|v| {
                    v["selected"] == expected
                        && v["references"].as_array().is_some_and(|refs| {
                            refs.iter()
                                .map(|r| r["key"].as_str().unwrap_or(""))
                                .eq(keys.iter().map(String::as_str))
                        })
                })
        })
    })
    .await
}
async fn traffic(ctx: &ScenarioCtx, path: &str, status: u16, marker: Option<&str>) -> Result<reqwest::Response> {
    traced_traffic(ctx, path, status, marker, None).await
}
async fn traced_traffic(
    ctx: &ScenarioCtx,
    path: &str,
    status: u16,
    marker: Option<&str>,
    trace: Option<&str>,
) -> Result<reqwest::Response> {
    let port = crate::port_config::PortConfig::load()
        .map_err(anyhow::Error::msg)?
        .require_port("EdgionPlugins", crate::port_config::PortKind::Http)
        .map_err(anyhow::Error::msg)?;
    let mut request = ctx
        .test_ctx
        .http_client
        .get(format!("{}/{}", ctx.test_ctx.with_http_port(port).http_url(), path))
        .header("host", "wasm-runtime-a.example.com");
    if let Some(trace) = trace {
        request = request
            .header("access_log", "test_store")
            .header("traceparent", crate::access_log_client::traceparent_for_marker(trace));
    }
    let response = request.timeout(Duration::from_secs(65)).send().await?;
    ensure!(response.status() == status, "unexpected response {}", response.status());
    ensure!(
        response.headers().get("x-wasm-resp").and_then(|v| v.to_str().ok()) == marker,
        "wrong guest response marker, expected {marker:?}"
    );
    Ok(response)
}

// Change only the Secret, then withdraw it while the descriptor still exists.
async fn private_url(ctx: &ScenarioCtx, ip: std::net::IpAddr) -> Result<()> {
    use base64::Engine as _;
    const SECRET: &str = "wasm-download";
    let cert = rcgen::generate_simple_self_signed(vec![ip.to_string()])?;
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        cert.cert.pem().into_bytes(),
        cert.signing_key.serialize_pem().into_bytes(),
    )
    .await?;
    let listener = tokio::net::TcpListener::bind((ip, 0)).await?;
    let addr = listener.local_addr()?;
    let server = axum_server::from_tcp_rustls(listener.into_std()?, tls)?;
    let downloads = Arc::new(AtomicUsize::new(0));
    let observed = downloads.clone();
    let routes = Router::new().route(
        "/signed-path/module",
        get(move |uri: axum::http::Uri| async move {
            if uri.query() != Some("witness") {
                observed.fetch_add(1, Ordering::SeqCst);
            }
            if matches!(uri.query(), Some("sig=second" | "sig=third" | "witness")) {
                GUEST
            } else {
                b"wrong digest" as &[u8]
            }
        }),
    );
    let task = tokio::spawn(server.serve(routes.into_make_service()));
    let result =
        async {
            let client = crate::dynamic::apply::build_client(&ctx.controller_url)?;
            apply(
            ctx,
            "EdgionConfigData",
            A,
            json!({"data":{"type":"WasmArtifact","config":{
                "sha256":format!("{:x}",Sha256::digest(GUEST)),
                "source":{"urlSecretRef":{"name":SECRET,"key":"url"},"fetch":{"tls":{"enabled":true,"verify":false}}}
            }}}),
        )
        .await?;
            wait(ctx, A, |v| v["state"] == "Invalid").await?;
            let secret = |sig: &str| {
                let url = format!("https://{addr}/signed-path/module?sig={sig}");
                let mut data = json!({"url":base64::engine::general_purpose::STANDARD.encode(url)});
                if sig == "third" {
                    data["probe"] = json!(base64::engine::general_purpose::STANDARD
                        .encode(format!("https://{addr}/signed-path/module?witness")));
                }
                serde_saphyr::to_string(
                    &json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":SECRET,"namespace":NS},"data":data}),
                )
            };
            for (sig, expected) in [("first", "DigestMismatch"), ("second", "Ready")] {
                crate::dynamic::apply::apply_yaml_documents(&client, &ctx.scenario_dir(), &secret(sig)?).await?;
                wait(ctx, A, |v| v["state"] == expected).await?;
            }
            plugin(ctx, &[A], false).await?;
            selected(ctx, &[A], Some(A)).await?;
            traffic(ctx, "headers", 200, Some("yes")).await?;
            // A second consumer can become ready only after the rotation is delivered.
            apply(ctx, "EdgionConfigData", B, json!({"data":{"type":"WasmArtifact","config":{
            "sha256":format!("{:x}",Sha256::digest(GUEST)),
            "source":{"urlSecretRef":{"name":SECRET,"key":"probe"},"fetch":{"tls":{"enabled":true,"verify":false}}}
        }}})).await?;
            wait(ctx, B, |v| v["state"] == "Invalid").await?;
            let before = downloads.load(Ordering::SeqCst);
            crate::dynamic::apply::apply_yaml_documents(&client, &ctx.scenario_dir(), &secret("third")?).await?;
            let synced = wait(ctx, B, |v| v["state"] == "Ready");
            tokio::pin!(synced);
            loop {
                tokio::select! {
                    result = &mut synced => {result?;break;}
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        traffic(ctx, "headers", 200, Some("yes")).await?;
                    }
                }
            }
            remove(ctx, B).await?;
            wait(ctx, B, |v| v["state"] == "Missing").await?;
            traffic(ctx, "headers", 200, Some("yes")).await?;
            ensure!(
                downloads.load(Ordering::SeqCst) == before,
                "valid credential rotation refetched ready module"
            );
            client.delete("Secret", Some(NS), SECRET).await?.error_for_status()?;
            wait(ctx, A, |v| v["state"] == "Invalid").await?;
            selected(ctx, &[A], None).await?;
            traffic(ctx, "headers", 500, None).await?;
            crate::dynamic::apply::apply_yaml_documents(&client, &ctx.scenario_dir(), &secret("third")?).await?;
            selected(ctx, &[A], Some(A)).await?;
            traffic(ctx, "headers", 200, Some("yes")).await?;
            ensure!(
                downloads.load(Ordering::SeqCst) == before + 1,
                "restored authority must fetch again"
            );
            client.delete("Secret", Some(NS), SECRET).await?.error_for_status()?;
            wait(ctx, A, |v| v["state"] == "Invalid").await
        }
        .await;
    task.abort();
    result
}

pub(super) async fn rollout(ctx: &ScenarioCtx) -> Result<()> {
    let mut second = GUEST.to_vec();
    let marker = second.windows(3).position(|s| s == b"yes").context("fixture marker")?;
    second[marker..marker + 3].copy_from_slice(b"new");
    let digest_b = format!("{:x}", Sha256::digest(&second));
    let count = Arc::new(AtomicUsize::new(0));
    let live = Arc::new(AtomicBool::new(false));
    let a = count.clone();
    let b = live.clone();
    // The obsolete request has a longer deadline than the cancellation
    // assertion. Dropping its handler proves that the Gateway closed the I/O.
    struct OnDisconnect(Arc<tokio::sync::Notify>);
    impl Drop for OnDisconnect {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }
    let started = Arc::new(tokio::sync::Notify::new());
    let disconnected = Arc::new(tokio::sync::Notify::new());
    let start = started.clone();
    let close = disconnected.clone();
    let server = Router::new()
        .route(
            "/signed-path/pending",
            get(move || async move {
                let _guard = OnDisconnect(close);
                start.notify_one();
                std::future::pending::<StatusCode>().await
            }),
        )
        .route("/signed-path/mismatch", get(|| async { "bad" }))
        .route(
            "/signed-path/a",
            get(move || async move {
                if a.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(GUEST)
                } else {
                    Err(StatusCode::GONE)
                }
            }),
        )
        .route(
            "/signed-path/b",
            get(move || async move {
                if b.load(Ordering::SeqCst) {
                    Ok(second)
                } else {
                    Err(StatusCode::SERVICE_UNAVAILABLE)
                }
            }),
        );
    // Use loopback for FS and the client pod interface for a remote Gateway.
    let target = ctx.target_socket_addr(ctx.test_ctx.http_port).await?;
    let route = tokio::net::UdpSocket::bind(if target.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await?;
    route.connect(target).await?;
    let listener = tokio::net::TcpListener::bind((route.local_addr()?.ip(), 0)).await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move { axum::serve(listener, server).await });
    let descriptor = |path: &str, digest: String| {
        json!({"data":{"type":"WasmArtifact","config":{
            "sha256":digest,"source":{"url":format!("http://{addr}/signed-path/{path}?signed-path=private"),"fetch":{"retry":{"attempts":1}}}
        }}})
    };
    let result = async {
        let rejected = status_request(ctx, "artifact", A)
            .bearer_auth("incorrect")
            .send()
            .await?;
        ensure!(
            matches!(rejected.status().as_u16(), 401 | 403),
            "status auth is missing"
        );
        use base64::Engine as _;
        let inline = base64::engine::general_purpose::STANDARD.encode(GUEST);
        apply(
            ctx,
            "EdgionConfigData",
            A,
            json!({"data":{"type":"WasmArtifact","config":{"source":{"inline":inline}}}}),
        )
        .await?;
        wait(ctx, A, |v| v["state"] == "Ready").await?;
        plugin(ctx, &[A], false).await?;
        selected(ctx, &[A], Some(A)).await?;
        traffic(ctx, "headers", 200, Some("yes")).await?;
        private_url(ctx, addr.ip()).await?;
        let mut pending = descriptor("pending", "a".repeat(64));
        pending["data"]["config"]["source"]["fetch"]["timeoutMs"] = json!(60000);
        apply(ctx, "EdgionConfigData", A, pending).await?;
        tokio::time::timeout(Duration::from_secs(15), started.notified())
            .await
            .context("pending fetch did not start")?;
        tokio::time::timeout(Duration::from_secs(15), async {
            apply(ctx, "EdgionConfigData", A, descriptor("mismatch", "a".repeat(64))).await?;
            disconnected.notified().await;
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("obsolete artifact HTTP request was not cancelled")??;
        wait(ctx, A, |v| v["state"] == "DigestMismatch").await?;
        apply(
            ctx,
            "EdgionConfigData",
            A,
            descriptor("a", format!("{:x}", Sha256::digest(GUEST))),
        )
        .await?;
        wait(ctx, A, |v| v["state"] == "Ready").await?;
        plugin(ctx, &[A], false).await?;
        selected(ctx, &[A], Some(A)).await?;
        traffic(ctx, "headers", 200, Some("yes")).await?;
        apply(ctx, "EdgionConfigData", B, descriptor("b", digest_b)).await?;
        wait(ctx, B, |v| {
            v["state"] == "FetchFailed" && v["refreshFailures"] == 0 && v["refreshFailed"] == false
        })
        .await?;
        plugin(ctx, &[B, A], false).await?;
        selected(ctx, &[B, A], Some(A)).await?;
        tokio::time::timeout(Duration::from_secs(3), traffic(ctx, "headers", 200, Some("yes"))).await??;
        let trace = uuid::Uuid::new_v4().to_string();
        let stream = traced_traffic(
            ctx,
            "stream-trickle/wasm-rollout/45/1000",
            200,
            Some("yes"),
            Some(&trace),
        )
        .await?;
        live.store(true, Ordering::SeqCst);
        selected(ctx, &[B, A], Some(B)).await?;
        traffic(ctx, "headers", 200, Some("new")).await?;
        plugin(ctx, &[A, B], false).await?;
        selected(ctx, &[A, B], Some(A)).await?;
        traffic(ctx, "headers", 200, Some("yes")).await?;
        plugin(ctx, &[B], false).await?;
        selected(ctx, &[B], Some(B)).await?;
        remove(ctx, A).await?;
        wait(ctx, A, |v| v["state"] == "Missing").await?;
        traffic(ctx, "headers", 200, Some("new")).await?;
        ensure!(
            stream.text().await?.contains("trickle-chunk-44;"),
            "pinned stream was cut short"
        );
        let entry = ctx
            .test_ctx
            .access_log_client()
            .get_access_log_with_retry(&trace, 15, 200)
            .await?;
        let log = entry.data["stage_logs"].to_string();
        ensure!(
            log.matches(&format!("wasm fallback={NS}/{A}")).count() == 1
                && !log.contains("signed-path")
                && !log.contains(B),
            "missing, duplicated or unsafe pinned fallback"
        );
        ensure!(count.load(Ordering::SeqCst) == 1, "unexpected refetch");
        count.store(0, Ordering::SeqCst);
        apply(
            ctx,
            "EdgionConfigData",
            A,
            descriptor("a", format!("{:x}", Sha256::digest(GUEST))),
        )
        .await?;
        plugin(ctx, &[B, A], false).await?;
        wait(ctx, A, |v| v["state"] == "Ready").await?;
        selected(ctx, &[B, A], Some(B)).await?;
        remove(ctx, B).await?;
        selected(ctx, &[B, A], Some(A)).await?;
        traffic(ctx, "headers", 200, Some("yes")).await?;
        remove(ctx, A).await?;
        selected(ctx, &[B, A], None).await?;
        traffic(ctx, "headers", 500, None).await?;
        plugin(ctx, &[A], true).await?;
        selected(ctx, &[A], None).await?;
        traffic(ctx, "headers", 200, None).await?;
        Ok(())
    }
    .await;
    task.abort();
    result
}
