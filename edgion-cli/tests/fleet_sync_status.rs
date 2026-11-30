use serde_json::{json, Value};
use std::collections::HashSet;
use std::process::{Command, Output};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

async fn endpoint(server: &MockServer, bearer: &str, replies: Vec<Value>, stale: bool) {
    delayed_endpoint(server, bearer, replies, stale, std::time::Duration::ZERO).await;
}

async fn delayed_endpoint(
    server: &MockServer,
    bearer: &str,
    replies: Vec<Value>,
    stale: bool,
    delay: std::time::Duration,
) {
    let n = replies.len();
    let replies = parking_lot::Mutex::new(replies.into_iter());
    Mock::given(method("GET"))
        .and(path("/api/v1/sync-status"))
        .and(header("authorization", format!("Bearer {bearer}").as_str()))
        .respond_with(move |request: &Request| {
            let (key, value) = request.url.query_pairs().next().unwrap();
            assert_eq!(key, "sample");
            let mut data = replies.lock().next().unwrap();
            data["sample"] = json!(if stale { "old" } else { value.as_ref() });
            ResponseTemplate::new(200)
                .set_delay(delay)
                .set_body_json(json!({"success":true,"data":data}))
        })
        .expect(n as u64)
        .mount(server)
        .await;
}

fn target(generation: &str, version: u64) -> Value {
    json!({"server_id":generation,"versions":{"Service":version}})
}

fn replica(id: &str, state: &str, version: u64) -> Value {
    json!({"instance_id":id,"kinds":{"Service":{"state":state,"applied_version":version,"server_id":"g1"}}})
}

async fn run(controller: &MockServer, peers: Vec<String>) -> Output {
    run_with_token(controller, peers, " gateway-only\n").await
}

async fn run_with_token(controller: &MockServer, peers: Vec<String>, token: &'static str) -> Output {
    let url = controller.uri();
    tokio::task::spawn_blocking(move || {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_edgion-cli"));
        cli.args([
            "--server",
            &url,
            "--token",
            "controller-only",
            "fleet-sync-status",
            "--kind",
            "Service",
        ])
        .env("EDGION_GATEWAY_ADMIN_TOKEN", token)
        .env_remove("EDGION_CA_CERT")
        .env("NO_PROXY", "*");
        for peer in peers {
            cli.args(["--gateway", &peer]);
        }
        cli.output().unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn blank_gateway_token_fails_before_sampling() {
    let controller = MockServer::start().await;
    let gateway = MockServer::start().await;
    let out = run_with_token(&controller, vec![gateway.uri()], " \n").await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("set EDGION_GATEWAY_ADMIN_TOKEN"));
    assert!(controller.received_requests().await.unwrap().is_empty());
    assert!(gateway.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn four_slow_healthy_gateways_fit_in_one_sampling_window() {
    let controller = MockServer::start().await;
    endpoint(
        &controller,
        "controller-only",
        vec![target("g1", 8), target("g1", 8)],
        false,
    )
    .await;
    let mut servers = Vec::new();
    for id in ["a", "b", "c", "d"] {
        let server = MockServer::start().await;
        delayed_endpoint(
            &server,
            "gateway-only",
            vec![replica(id, "watching", 8)],
            false,
            std::time::Duration::from_secs(8),
        )
        .await;
        servers.push(server);
    }
    let out = run(&controller, servers.iter().map(MockServer::uri).collect()).await;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = report["gateways"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["instance_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
}

#[tokio::test]
async fn stable_baseline_requires_every_selected_replica_to_converge() {
    for (second_version, success) in [(8, true), (7, false)] {
        let controller = MockServer::start().await;
        let a = MockServer::start().await;
        let b = MockServer::start().await;
        endpoint(
            &controller,
            "controller-only",
            vec![target("g1", 8), target("g1", 8)],
            false,
        )
        .await;
        endpoint(&a, "gateway-only", vec![replica("a", "watching", 8)], false).await;
        endpoint(
            &b,
            "gateway-only",
            vec![replica("b", "watching", second_version)],
            false,
        )
        .await;
        let out = run(&controller, vec![a.uri(), b.uri()]).await;
        assert_eq!(
            out.status.success(),
            success,
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["converged"], success);
        assert_eq!(report["gateways"][0]["kinds"]["Service"]["status"], "converged");
        assert_eq!(
            report["gateways"][1]["kinds"]["Service"]["status"],
            if success { "converged" } else { "behind" }
        );
        let mut challenges = HashSet::new();
        for server in [&controller, &a, &b] {
            for req in server.received_requests().await.unwrap() {
                assert!(challenges.insert(req.url.query().unwrap().to_owned()));
            }
        }
    }
}

#[tokio::test]
async fn failed_stale_missing_and_unreachable_observations_remain_visible() {
    let controller = MockServer::start().await;
    endpoint(
        &controller,
        "controller-only",
        vec![target("g1", 8), target("g1", 8)],
        false,
    )
    .await;
    let mut servers = Vec::new();
    let mut peers = Vec::new();
    for (id, state, stale) in [
        ("a", "failed", false),
        ("b", "watching", true),
        ("c", "syncing", false),
        ("d", "missing", false),
    ] {
        let server = MockServer::start().await;
        let mut data = replica(id, state, 8);
        if state == "missing" {
            data["kinds"] = json!({});
        }
        endpoint(&server, "gateway-only", vec![data], stale).await;
        peers.push(server.uri());
        servers.push(server);
    }
    // Reserve the port without listening so the CLI gets a connection refusal.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
    peers.push(format!("http://{}", socket.local_addr().unwrap()));
    let out = run(&controller, peers).await;
    drop(socket);
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = report["gateways"].as_array().unwrap();
    let statuses: Vec<_> = rows
        .iter()
        .map(|r| r["kinds"]["Service"]["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        [
            "failed",
            "unavailable",
            "syncing",
            "missing_gateway_kind",
            "unavailable"
        ]
    );
    assert_eq!(rows[1]["error"], "stale Gateway sample");
    assert_eq!(rows[4]["error"], "unreachable");
}

#[tokio::test]
async fn generation_change_and_target_change_invalidate_comparison() {
    for closing in [target("g2", 8), target("g1", 9)] {
        let controller = MockServer::start().await;
        let gateway = MockServer::start().await;
        endpoint(&controller, "controller-only", vec![target("g1", 8), closing], false).await;
        endpoint(&gateway, "gateway-only", vec![replica("a", "watching", 8)], false).await;
        let out = run(&controller, vec![gateway.uri()]).await;
        assert!(!out.status.success());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["gateways"][0]["kinds"]["Service"]["status"], "unstable_baseline");
    }
}

#[tokio::test]
async fn distinct_origins_returning_same_instance_are_both_incomparable() {
    let controller = MockServer::start().await;
    let a = MockServer::start().await;
    let b = MockServer::start().await;
    endpoint(
        &controller,
        "controller-only",
        vec![target("g1", 8), target("g1", 8)],
        false,
    )
    .await;
    for peer in [&a, &b] {
        endpoint(peer, "gateway-only", vec![replica("same", "watching", 8)], false).await;
    }
    let out = run(&controller, vec![a.uri(), b.uri()]).await;
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    for row in report["gateways"].as_array().unwrap() {
        assert_eq!(row["kinds"]["Service"]["status"], "duplicate_instance");
    }
}

#[tokio::test]
async fn invalid_gateway_origin_is_rejected_before_contacting_controller() {
    let controller = MockServer::start().await;
    let out = run(&controller, vec!["https://private-marker@localhost".to_owned()]).await;
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("private-marker"));
    assert!(controller.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn old_gateway_generation_cannot_match_the_current_version() {
    let controller = MockServer::start().await;
    let gateway = MockServer::start().await;
    endpoint(
        &controller,
        "controller-only",
        vec![target("g2", 8), target("g2", 8)],
        false,
    )
    .await;
    endpoint(&gateway, "gateway-only", vec![replica("a", "watching", 8)], false).await;
    let out = run(&controller, vec![gateway.uri()]).await;
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report["gateways"][0]["kinds"]["Service"]["status"],
        "generation_mismatch"
    );
}
