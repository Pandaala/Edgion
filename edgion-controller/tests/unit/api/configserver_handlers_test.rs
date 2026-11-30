use super::*;
use axum::body::to_bytes;
use serde_json::{json, Value};

#[tokio::test]
async fn large_processed_spec_does_not_count_against_the_route_status_response() {
    let resource = json!({
        "kind": "TLSRoute",
        "metadata": {"namespace":"shop","name":"checkout","annotations":{"private":"omit"}},
        "spec": {"resolvedListeners": [{"hostnames": ["a".repeat(super::super::bounded_json::MAX_JSON_BYTES)]}]},
        "status": {"parents":[{
            "parentRef":{"name":"edge"}, "controllerName":"example.net/gateway",
            "conditions":[{"type":"Accepted","status":"True","reason":"Accepted","message":"omit"}]
        }]}
    });
    let response = route_status_response(Some(resource)).unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "success":true,
            "data":{
                "kind":"TLSRoute", "metadata":{"namespace":"shop","name":"checkout"},
                "status":{"parents":[{
                    "parentRef":{"name":"edge"}, "controllerName":"example.net/gateway",
                    "conditions":[{"type":"Accepted","status":"True","reason":"Accepted"}]
                }]}
            }
        })
    );
}
