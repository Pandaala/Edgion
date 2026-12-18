use super::*;
use crate::ctx::EdgionHttpContext;
use crate::plugins::runtime::traits::session::MockPluginSession;
use crate::request_body::BodyReadError;
use http::{HeaderMap, HeaderValue};
use serde_json::json;

fn config() -> GraphqlRateLimitConfig {
    serde_json::from_value(json!({
        "schema": "type Query { users(first: Int = 10): [User!]! } type User { name: String! }",
        "costRules": [{"field":"Query.users", "multipliers":["first"]}],
        "redisRef": "unit/graphql-missing-client",
        "policies": [{"rate":100, "interval":"1h", "algorithm":"FixedWindow"}],
        "onRedisFailure":"Allow"
    }))
    .unwrap()
}

fn filter(cap: Option<&str>) -> Box<dyn RequestFilter> {
    GraphqlRateLimit::create(
        &config(),
        "unit/graphql/#0",
        cap.map(|cap| BodyRequirement {
            max_body_size: Some(cap.into()),
            ..BodyRequirement::fail_close()
        }),
    )
    .unwrap()
}

fn session(method: &'static str, body_len: u64, declared: bool, query: Option<&'static str>) -> MockPluginSession {
    let mut session = MockPluginSession::new();
    session.expect_set_response_header().returning(|_, _| Ok(()));
    let mut ctx = EdgionHttpContext::default();
    ctx.request_info.in_request_body_stage = true;
    session.expect_ctx().return_const(ctx);
    session.expect_get_method().return_const(method.to_owned());
    session.expect_declares_body().return_const(Some(declared));
    session
        .expect_request_body_available_len()
        .returning(move |_| Ok(body_len));
    session.expect_request_query().return_const(query);
    let mut headers = HeaderMap::new();
    headers.insert(http::header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    session.expect_request_header_map().return_const(headers);
    session.expect_record_error().return_const(());
    session.expect_record_outcome().return_const(());
    session.expect_key_get().return_const(Some("unit-identity".to_owned()));
    session
}

fn status(result: PluginRunningResult) -> u16 {
    match result {
        PluginRunningResult::ErrResponse { status, .. } => status,
        other => panic!("expected fixed rejection, got {other:?}"),
    }
}

#[test]
fn constructor_checks_schema_and_absolute_body_policy() {
    let mut invalid = config();
    invalid.schema = "type Query { missing: Absent }".into();
    assert!(GraphqlRateLimit::create(&invalid, "unit", None).is_none());
    assert!(GraphqlRateLimit::create(
        &config(),
        "unit",
        Some(BodyRequirement {
            max_body_size: Some("65k".into()),
            ..Default::default()
        })
    )
    .is_none());
    assert!(!filter(None).requires_materialized_request_body());
}

#[test]
fn constructor_independently_rejects_leaf_multiplier_rules() {
    let mut invalid = config();
    invalid.schema = "type Query { ids(first:Int=100):[Int] }".into();
    invalid.cost_rules[0].field = "Query.ids".into();
    assert!(GraphqlRateLimit::create(&invalid, "unit", None).is_none());
    invalid.cost_rules[0].multipliers.clear();
    assert!(GraphqlRateLimit::create(&invalid, "unit", None).is_some());
}

#[tokio::test]
async fn transport_rejections_precede_reads_and_memory_admission_follows_reads() {
    let _evaluation_test_guard = EVALUATION_TEST_LOCK.lock().await;
    let filter = filter(None);
    let mut log = PluginLog::new("GraphqlRateLimit");

    let mut post_url = session("POST", 10, true, Some("query=%7Busers%7Bname%7D%7D"));
    post_url.expect_read_request_body().times(0);
    assert_eq!(status(filter.run_request(&mut post_url, &mut log).await), 400);

    let mut large_post = session("POST", MAX_ENVELOPE_BYTES as u64 + 1, true, None);
    large_post.expect_read_request_body().times(0);
    assert_eq!(status(filter.run_request(&mut large_post, &mut log).await), 413);

    static LARGE_QUERY: [u8; MAX_ENVELOPE_BYTES + 1] = [b'a'; MAX_ENVELOPE_BYTES + 1];
    let raw = std::str::from_utf8(&LARGE_QUERY).unwrap();
    let mut large_get = session("GET", 0, false, Some(raw));
    large_get.expect_read_request_body().times(0);
    assert_eq!(status(filter.run_request(&mut large_get, &mut log).await), 413);

    let mut get_body = session("GET", 1, true, Some("query=%7Busers%7Bname%7D%7D"));
    get_body.expect_read_request_body().times(0);
    assert_eq!(status(filter.run_request(&mut get_body, &mut log).await), 400);

    graphql_request::with_busy_budget(async {
        let mut busy = session("POST", 2, true, None);
        busy.expect_read_request_body()
            .times(1)
            .return_once(|_| Ok(Bytes::from_static(b"{}")));
        assert_eq!(status(filter.run_request(&mut busy, &mut log).await), 503);
        assert!(busy.ctx().response_cache_graphql_proof.get().is_none());
        let mut get = session("GET", 0, false, Some("query=%7Busers%7Bname%7D%7D"));
        get.expect_read_request_body().times(0);
        assert_eq!(status(filter.run_request(&mut get, &mut log).await), 503);
        let mut unavailable = session("POST", 2, true, None);
        unavailable
            .expect_read_request_body()
            .return_once(|_| Err(BodyReadError::Unimplemented));
        assert_eq!(status(filter.run_request(&mut unavailable, &mut log).await), 500);
    })
    .await;

    let body = br#"{"query":"{ users { name } }"}"#;
    let mut valid = session("POST", body.len() as u64, true, None);
    valid.expect_read_request_body().return_once(move |_| {
        assert_eq!(graphql_request::evaluation_bytes(), 0);
        Ok(Bytes::from_static(body))
    });
    assert_eq!(
        filter.run_request(&mut valid, &mut log).await,
        PluginRunningResult::GoodNext
    );
    assert_eq!(graphql_request::evaluation_bytes(), 0);

    // The borrowed query returned by the mock represents the current URI. This
    // test forbids the entry-frozen and copying APIs, as production borrows it.
    let mut current_get = session("GET", 0, false, Some("query=%7Busers(first%3A20)%7Bname%7D%7D"));
    current_get.expect_get_query().times(0);
    current_get.expect_get_query_param().times(0);
    current_get.expect_read_request_body().times(0);
    assert_eq!(
        filter.run_request(&mut current_get, &mut log).await,
        PluginRunningResult::GoodNext
    );

    let lowered = super::tests::filter(Some("8"));
    let mut get_cap = session("GET", 0, false, Some("query=%7Busers%7Bname%7D%7D"));
    assert_eq!(status(lowered.run_request(&mut get_cap, &mut log).await), 413);
}

#[tokio::test]
async fn completed_estimate_is_visible_before_capacity_or_dependency_outcome() {
    let _lock = EVALUATION_TEST_LOCK.lock().await;
    for capacity in [5, 100] {
        let mut config = config();
        config.show_query_cost = true;
        config.policies[0].rate = capacity;
        let filter = GraphqlRateLimit::create(&config, "unit/visible", None).unwrap();
        let mut session = session("GET", 0, false, Some("query=%7Busers(first%3A10)%7Bname%7D%7D"));
        let mut log = PluginLog::new("GraphqlRateLimit");
        let result = filter.run_request(&mut session, &mut log).await;
        assert!(log.contains("cost=12"));
        if capacity == 5 {
            assert_eq!(status(result), 429);
        } else {
            assert_eq!(result, PluginRunningResult::GoodNext);
        }
    }
}

#[tokio::test]
async fn root_capacity_is_prechecked_before_total_debit_and_absent_root_is_skipped() {
    let _guard = EVALUATION_TEST_LOCK.lock().await;
    let mut config = config();
    config.root_quotas = serde_json::from_value(json!([{
        "name":"users","field":"Query.users","policies":[{"rate":5,"interval":"1h"}]
    }]))
    .unwrap();
    let filter = GraphqlRateLimit::create(&config, "unit/root-capacity", None).unwrap();
    let bytes = Bytes::from_static(br#"{"query":"{users(first:10){name}}"}"#);
    let mut mock = session("POST", bytes.len() as u64, true, None);
    mock.expect_read_request_body().returning(move |_| Ok(bytes.clone()));
    let mut log = PluginLog::new("GraphqlRateLimit");
    assert_eq!(status(filter.run_request(&mut mock, &mut log).await), 429);
    assert!(log.render_for_test().contains("deny policy capacity"));
    assert!(!log.render_for_test().contains("redis"));
    config
        .schema
        .push_str(" type Mutation { users(first:Int=10):[User!]! }");
    config.root_quotas[0].field = "Mutation.users".into();
    let filter = GraphqlRateLimit::create(&config, "unit/root-absent", None).unwrap();
    let bytes = Bytes::from_static(br#"{"query":"{users(first:10){name}}"}"#);
    let mut mock = session("POST", bytes.len() as u64, true, None);
    mock.expect_read_request_body().returning(move |_| Ok(bytes.clone()));
    let mut log = PluginLog::new("GraphqlRateLimit");
    assert_eq!(
        filter.run_request(&mut mock, &mut log).await,
        PluginRunningResult::GoodNext
    );
    assert!(!log.render_for_test().contains("deny policy capacity"));
}
