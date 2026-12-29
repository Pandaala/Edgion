use serde_json::{json, Value};
use std::process::{Command, Output};
use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ENDPOINT: &str = "/api/v1/diagnostics/certificates";

async fn run(server: &MockServer, target: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_edgion-cli"));
    cmd.env_remove("EDGION_CA_CERT")
        .env("NO_PROXY", "*")
        .env("EDGION_TOKEN", "cert-test")
        .env("EDGION_GATEWAY_ADMIN_TOKEN", "gateway-test")
        .args(["--server", &server.uri()]);
    if let Some(target) = target {
        cmd.args(["-t", target]);
    }
    cmd.arg("cert").args(args);
    tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap()
}

fn row() -> Value {
    json!({
        "namespace":"shop","name":"site","source":"Secret","resourceVersion":"42","state":"Observed",
        "lastUpdateRejected":false,"reasons":[], "extra":"private-detail",
        "certificate":{"serialNumber":"ab:01","subject":"CN=site","issuer":"CN=issuer",
          "dnsNames":["site.example"],"dnsNamesTruncated":false,"keyAlgorithm":"RSA",
          "notBefore":"2026-12-01T00:00:00Z","notAfter":"2027-01-01T00:00:00Z",
          "remainingSeconds":1000,"timeStatus":"Valid","chainLength":1}
    })
}

fn stdout(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("private-detail"));
    text
}

#[tokio::test]
async fn controller_list_uses_secret_namespace_and_renders_page_hint() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ENDPOINT))
        .and(header("authorization", "Bearer cert-test"))
        .and(query_param("namespace", "shop"))
        .and(query_param_is_missing("name"))
        .and(query_param("limit", "1"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success":true,"data":{"role":"Controller","items":[row()],"nextOffset":3}
        })))
        .expect(2)
        .mount(&server)
        .await;
    for target in [None, Some("server")] {
        let text = stdout(
            run(
                &server,
                target,
                &["list", "-n", "shop", "--limit", "1", "--offset", "2"],
            )
            .await,
        );
        for field in ["shop/site", "42", "ab:01", "Observed", "2027-01-01", "--offset 3"] {
            assert!(text.contains(field), "{text}");
        }
    }
}

#[tokio::test]
async fn table_marks_rejected_updates_and_sanitizes_long_control_sequences() {
    let server = MockServer::start().await;
    let mut retained = row();
    retained["source"] = json!("EdgionTls");
    retained["state"] = json!("Retained");
    retained["lastUpdateRejected"] = json!(true);
    retained["owner"] = json!(format!("shop/\x1b[1m{}", "x".repeat(400)));
    Mock::given(path(ENDPOINT))
        .and(query_param_is_missing("namespace"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success":true,"data":{"role":"Gateway","items":[retained]}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let text = stdout(run(&server, Some("client"), &["list", "-o", "table"]).await);
    assert!(text.contains("Retained (update rejected)"));
    assert!(text.contains("..."));
    assert!(!text.contains('\x1b'));
}

#[tokio::test]
async fn gateway_get_preserves_distinct_references_in_structured_formats() {
    let server = MockServer::start().await;
    let mut first = row();
    first["source"] = json!("Gateway");
    first["owner"] = json!("shop/public");
    first["listener"] = json!("https");
    first["state"] = json!("Loaded");
    let mut second = first.clone();
    second["listener"] = json!("admin");
    Mock::given(method("GET"))
        .and(path(format!("{ENDPOINT}/shop/site")))
        .and(header("authorization", "Bearer gateway-test"))
        .and(query_param_is_missing("name"))
        .and(query_param_is_missing("namespace"))
        .and(query_param("limit", "20"))
        .and(query_param("offset", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success":true,"data":{"role":"Gateway","items":[first,second]}
        })))
        .expect(2)
        .mount(&server)
        .await;
    for format in ["json", "yaml"] {
        let text = stdout(run(&server, Some("client"), &["get", "site", "-n", "shop", "-o", format]).await);
        let page: Value = if format == "json" {
            serde_json::from_str(&text).unwrap()
        } else {
            edgion_resources::yaml::from_str(&text).unwrap()
        };
        assert_eq!(page["items"][0]["listener"], "https");
        assert_eq!(page["items"][1]["listener"], "admin");
        assert_eq!(page["items"][1]["certificate"]["serialNumber"], "ab:01");
        assert!(page.get("nextOffset").is_none());
    }
}

#[tokio::test]
async fn named_request_defaults_to_default_and_empty_page_is_valid() {
    let server = MockServer::start().await;
    Mock::given(path(format!("{ENDPOINT}/default/site")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success":true,"data":{"role":"Controller","items":[]}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let text = stdout(run(&server, None, &["get", "site", "-o", "json"]).await);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({"role":"Controller","items":[]})
    );
}

#[tokio::test]
async fn wrong_or_missing_role_is_rejected_even_on_empty_pages() {
    for (target, page) in [
        ("client", json!({"role":"Controller","items":[row()]})),
        ("client", json!({"role":"Controller","items":[]})),
        ("center", json!({"role":"Gateway","items":[]})),
        ("server", json!({"role":"Gateway","items":[]})),
        ("client", json!({"items":[]})),
    ] {
        let server = MockServer::start().await;
        Mock::given(path(ENDPOINT))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"success":true,"data":page})))
            .expect(1)
            .mount(&server)
            .await;
        let result = run(&server, Some(target), &["list", "-o", "json"]).await;
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
    }
}

#[tokio::test]
async fn gateway_auth_never_falls_back_to_controller_credentials() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".edgion")).unwrap();
    std::fs::write(home.path().join(".edgion/token"), "controller-cache").unwrap();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_edgion-cli"));
        cmd.env("HOME", home.path())
            .env("NO_PROXY", "*")
            .env_remove("EDGION_CA_CERT")
            .env_remove("EDGION_TOKEN")
            .env_remove("EDGION_GATEWAY_ADMIN_TOKEN")
            .args(["-t", "client", "--server", &server.uri()]);
        cmd
    };
    for mut cmd in [command(), {
        let mut cmd = command();
        cmd.env("EDGION_TOKEN", "controller-only")
            .env("EDGION_GATEWAY_ADMIN_TOKEN", "  ");
        cmd
    }] {
        let result = tokio::task::spawn_blocking(move || cmd.args(["cert", "list"]).output().unwrap())
            .await
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("EDGION_GATEWAY_ADMIN_TOKEN"));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    Mock::given(path(ENDPOINT))
        .and(header("authorization", "Bearer explicit-test"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"success":true,"data":{"role":"Gateway","items":[]}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let mut cmd = command();
    cmd.env("EDGION_GATEWAY_ADMIN_TOKEN", "env-test")
        .args(["--token", "explicit-test", "cert", "list"]);
    stdout(
        tokio::task::spawn_blocking(move || cmd.output().unwrap())
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn invalid_requests_fail_locally() {
    let server = MockServer::start().await;
    for args in [
        &["get", "../site"][..],
        &["list", "--limit", "51"],
        &["list", "--offset", "10001"],
    ] {
        let result = run(&server, None, args).await;
        assert!(!result.status.success());
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_mismatched_or_oversized_responses_are_never_echoed() {
    for response in [
        ResponseTemplate::new(403).set_body_string("private-detail"),
        ResponseTemplate::new(200).set_body_string("private-detail"),
        ResponseTemplate::new(200).set_body_json(json!({"success":true,"data":{"role":"Controller","items":[row()]}})),
        ResponseTemplate::new(200).set_body_json(
            json!({"success":true,"data":{"role":"Controller","items":[]},"padding":"private-detail".repeat(800_000)}),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(path(format!("{ENDPOINT}/default/site")))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let result = run(&server, None, &["get", "site"]).await;
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        let error = String::from_utf8(result.stderr).unwrap();
        for value in ["private-detail", "cert-test", &server.uri()] {
            assert!(!error.contains(value));
        }
    }
}
