use serde_json::{json, Value};
use std::process::{Command, Output};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn run(format: &str, pages: &[(Option<&str>, ResponseTemplate)]) -> Output {
    // Synthetic cache cursors exercise client-side filtering across page boundaries.
    let server = MockServer::start().await;
    for (cursor, response) in pages {
        let request = Mock::given(method("GET")).and(path("/configserver/HTTPRoute/list"));
        match cursor {
            Some(token) => request.and(query_param("continue", *token)),
            None => request.and(query_param_is_missing("continue")),
        }
        .respond_with(response.clone())
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_edgion-cli"));
    command.env_remove("EDGION_CA_CERT").env("NO_PROXY", "*").args([
        "--server",
        &server.uri(),
        "--token",
        "cli-test",
        "-t",
        "server",
        "get",
        "HTTPRoute",
        "-n",
        "shop",
        "--all",
        "-o",
        format,
    ]);
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

fn route(name: &str) -> Value {
    json!({
        "kind": "HTTPRoute",
        "metadata": {"name": name, "namespace": "shop"},
        "spec": {"rules": [{"backendRefs": [{"name": name, "port": 8080}]}]}
    })
}

fn page(items: Vec<Value>, next: Option<&str>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "data": items, "count": items.len(), "continue_token": next
    }))
}

#[tokio::test]
async fn aggregate_keeps_nested_items_in_order_across_an_empty_filtered_page() {
    let hidden = json!({"metadata": {"name": "hidden", "namespace": "other"}});
    let pages = [
        (None, page(vec![route("zulu"), route("alpha")], Some("second"))),
        (Some("second"), page(vec![hidden], Some("third"))),
        (Some("third"), page(vec![route("bravo")], None)),
    ];
    for format in ["json", "yaml"] {
        let output = run(format, &pages).await;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let items: Value = match format {
            "json" => serde_json::from_slice(&output.stdout).unwrap(),
            _ => edgion_resources::yaml::from_slice(&output.stdout).unwrap(),
        };
        assert_eq!(items, json!([route("zulu"), route("alpha"), route("bravo")]));
    }
}

#[tokio::test]
async fn late_error_leaves_only_streamed_table_rows_on_stdout() {
    let pages = [
        (None, page(vec![route("zulu")], Some("second"))),
        (Some("second"), page(vec![route("alpha")], Some("expired"))),
        (Some("expired"), ResponseTemplate::new(410)),
    ];
    for format in ["json", "yaml", "table", "wide"] {
        let output = run(format, &pages).await;
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Pagination token is invalid or expired"));
        if matches!(format, "table" | "wide") {
            let rows = String::from_utf8(output.stdout).unwrap();
            assert!(rows.find("zulu").unwrap() < rows.find("alpha").unwrap());
            assert_eq!(rows.matches("RESOURCE_VERSION").count(), usize::from(format == "wide"));
        } else {
            assert!(output.stdout.is_empty());
        }
    }
}
