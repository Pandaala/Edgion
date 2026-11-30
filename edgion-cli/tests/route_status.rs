use edgion_resources::constants::CACHE_NOT_FOUND_HEADER;
use serde_json::{json, Value};
use std::process::{Command, Output};
use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn run(kind: &str, namespace: Option<&str>, response: ResponseTemplate) -> Output {
    match namespace {
        Some(ns) => run_query(kind, &["-n", ns], Some(ns), response).await,
        None => run_query(kind, &[], Some("default"), response).await,
    }
}

async fn run_query(kind: &str, args: &[&str], namespace: Option<&str>, response: ResponseTemplate) -> Output {
    let server = MockServer::start().await;
    let request = Mock::given(method("GET"))
        .and(path(format!("/configserver/{kind}/route-status")))
        .and(query_param("name", "checkout"))
        .and(header("authorization", "Bearer cli-test"));
    match namespace {
        Some(ns) => request.and(query_param("namespace", ns)),
        None => request.and(query_param_is_missing("namespace")),
    }
    .respond_with(response)
    .expect(1)
    .mount(&server)
    .await;
    let mut command = Command::new(env!("CARGO_BIN_EXE_edgion-cli"));
    command.env_remove("EDGION_CA_CERT").env("NO_PROXY", "*").args([
        "--server",
        &server.uri(),
        "--token",
        "cli-test",
        "-t",
        "server",
        "route-status",
        &kind.to_ascii_lowercase(),
        "checkout",
    ]);
    command.args(args);
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn bare_uses_exact_absent_namespace_and_checks_the_returned_identity() {
    let mut bare = envelope("TLSRoute", "default");
    bare["data"]["metadata"].as_object_mut().unwrap().remove("namespace");
    let result = report(
        run_query(
            "TLSRoute",
            &["--bare"],
            None,
            ResponseTemplate::new(200).set_body_json(bare),
        )
        .await,
    );
    assert_eq!(result["namespace"], Value::Null);
    assert_eq!(result["state"], "noStatus");
    let wrong_identity = run_query(
        "TLSRoute",
        &["--bare"],
        None,
        ResponseTemplate::new(200).set_body_json(envelope("TLSRoute", "default")),
    )
    .await;
    assert!(!wrong_identity.status.success());
    assert!(wrong_identity.stdout.is_empty());
}

fn envelope(kind: &str, namespace: &str) -> Value {
    json!({"success": true, "data": {
        "kind": kind, "metadata": {"namespace": namespace, "name": "checkout"},
        "spec": {"currentStatus": {"parents": []}}
    }})
}

fn report(output: Output) -> Value {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn keeps_each_full_parent_and_writer_with_its_conditions_for_all_five_kinds() {
    let parent = json!({"group":"gateway.networking.k8s.io","kind":"Gateway","namespace":"infra","name":"edge","sectionName":"https","port":443});
    let other_parent = json!({"group":"","kind":"Service","namespace":"shop","name":"edge","port":8443});
    let accepted = json!({"type":"Accepted","status":"True","reason":"Accepted"});
    let rejected = json!({"type":"Accepted","status":"False","reason":"NotAllowedByListeners"});
    let unresolved = json!({"type":"ResolvedRefs","status":"False","reason":"BackendNotFound"});
    let parents = json!([
        {"parentRef":parent,"controllerName":"example.net/blue","conditions":[accepted,unresolved]},
        {"parentRef":other_parent,"controllerName":"example.net/blue","conditions":[rejected]},
        {"parentRef":parent,"controllerName":"example.net/green","conditions":[rejected]}
    ]);
    for kind in ["HTTPRoute", "GRPCRoute", "TCPRoute", "TLSRoute", "UDPRoute"] {
        let mut body = envelope(kind, "shop");
        body["data"]["status"] = json!({"parents":parents});
        body["data"]["status"]["parents"][0]["conditions"][0]["message"] = json!("private detail");
        let result = report(run(kind, Some("shop"), ResponseTemplate::new(200).set_body_json(body)).await);
        assert_eq!(
            result,
            json!({"source":"controllerPublishedCache","kind":kind,"namespace":"shop","name":"checkout","state":"reported","parents":parents})
        );
    }
}

#[tokio::test]
async fn distinguishes_missing_resource_missing_status_and_empty_parents() {
    let absent = report(
        run(
            "HTTPRoute",
            None,
            ResponseTemplate::new(404).insert_header(CACHE_NOT_FOUND_HEADER, "true"),
        )
        .await,
    );
    assert_eq!(absent["state"], "notInCache");
    let mut body = envelope("HTTPRoute", "default");
    let missing = report(run("HTTPRoute", None, ResponseTemplate::new(200).set_body_json(&body)).await);
    assert_eq!(missing["state"], "noStatus");
    body["data"]["status"] = json!({"parents":[]});
    let empty = report(run("HTTPRoute", None, ResponseTemplate::new(200).set_body_json(body)).await);
    assert_eq!(empty["state"], "noParents");
    assert_eq!(empty["parents"], json!([]));
}

#[tokio::test]
async fn failed_queries_never_print_an_observation() {
    let mut malformed = envelope("HTTPRoute", "default");
    malformed["data"]["status"] = json!({"parents":[{"controllerName":"example.net/controller"}]});
    for (response, diagnostic) in [
        (ResponseTemplate::new(403).set_body_string("private detail"), "HTTP 403"),
        (ResponseTemplate::new(404), "HTTP 404"),
        (
            ResponseTemplate::new(404)
                .insert_header(CACHE_NOT_FOUND_HEADER, "true")
                .set_body_string("private detail"),
            "unexpected Controller cache 404",
        ),
        (ResponseTemplate::new(503), "HTTP 503"),
        (
            ResponseTemplate::new(200).set_body_json(malformed),
            "invalid Controller cache response",
        ),
        (
            ResponseTemplate::new(200).set_body_json(envelope("GRPCRoute", "default")),
            "unexpected Controller cache response",
        ),
    ] {
        let output = run("HTTPRoute", None, response).await;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(diagnostic), "{error}");
        assert!(!error.contains("private detail"));
    }
}
