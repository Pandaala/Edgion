use super::*;

fn dfa(pattern: &str) -> Arc<dense::DFA<Vec<u32>>> {
    Arc::new(dense::Builder::new().build(pattern).unwrap())
}

#[test]
fn regex_stops_after_unanchored_match() {
    let mut scanner = StreamingRegexScanner::new(dfa("needle")).unwrap();
    assert_eq!(scanner.push("prefix nee").unwrap(), ScanControl::Continue);
    assert_eq!(scanner.push("dle suffix").unwrap(), ScanControl::Stop);
    assert!(scanner.finish().unwrap());
}

#[test]
fn regex_eoi_resolves_end_anchor() {
    let mut scanner = StreamingRegexScanner::new(dfa("needle$")).unwrap();
    assert_eq!(scanner.push("needle").unwrap(), ScanControl::Continue);
    assert!(scanner.finish().unwrap());

    let mut scanner = StreamingRegexScanner::new(dfa("needle$")).unwrap();
    assert_eq!(scanner.push("needle!").unwrap(), ScanControl::Continue);
    assert!(!scanner.finish().unwrap());
}

#[test]
fn regex_empty_pattern_matches() {
    let scanner = StreamingRegexScanner::new(dfa("")).unwrap();
    assert!(scanner.finish().unwrap());
}

/// Feeds fixed chunk boundaries to a pull-based scanner, mirroring the body
/// snapshot reader without request-body storage.
struct ChunksReader<'a> {
    chunks: std::slice::Iter<'a, &'a [u8]>,
    current: &'a [u8],
}

impl<'a> ChunksReader<'a> {
    fn new(chunks: &'a [&'a [u8]]) -> Self {
        Self {
            chunks: chunks.iter(),
            current: &[],
        }
    }
}

impl Read for ChunksReader<'_> {
    fn read(&mut self, target: &mut [u8]) -> std::io::Result<usize> {
        while self.current.is_empty() {
            match self.chunks.next() {
                Some(chunk) => self.current = chunk,
                None => return Ok(0),
            }
        }
        let read = self.current.len().min(target.len());
        target[..read].copy_from_slice(&self.current[..read]);
        self.current = &self.current[read..];
        Ok(read)
    }
}

async fn scan_json(input: &[&[u8]], path: &str, limit: usize) -> JsonScanValue {
    let path = Arc::new(DefiniteJsonPath::parse(path).unwrap());
    JsonPathScanner::new(path, limit).scan(ChunksReader::new(input))
}

#[test]
fn shared_json_path_scanners_keep_document_results_independent() {
    let path = Arc::new(DefiniteJsonPath::parse(r#"$["a.b"][1].value"#).unwrap());
    let weak = Arc::downgrade(&path);
    let valid = JsonPathScanner::new(Arc::clone(&path), 64);
    let invalid = JsonPathScanner::new(Arc::clone(&path), 64);
    drop(path);
    assert!(weak.upgrade().is_some());
    let result = valid.scan(&br#"{"a.b":[0,{"value":"good"}]}"#[..]);
    assert!(matches!(
        invalid.scan(&br#"{"a.b":[0,{"value":"discard"}]} trailing"#[..]),
        JsonScanValue::Missing
    ));
    assert!(weak.upgrade().is_none());
    assert!(matches!(result, JsonScanValue::Value(Value::Str(value)) if value.as_ref() == "good"));
}

#[tokio::test]
async fn truncated_and_malformed_json_bodies_return_missing() {
    for input in [
        &[br#"{"a":"#.as_slice()][..],
        &[br#"{"a":1"#.as_slice(), b" ".as_slice()][..],
        &[br#"{"a":1,}"#.as_slice()][..],
        &[b"".as_slice()][..],
    ] {
        assert!(matches!(scan_json(input, "$.a", 16).await, JsonScanValue::Missing));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn chunked_json_path_scan_owns_quoted_members_indices_and_root() {
    let chunks: &[&[u8]] = &[br#"{"a.b":[0,{"value":"sel"#, br#"ected"}]}"#];
    let result = scan_json(chunks, r#"$["a.b"][1].value"#, 64).await;
    assert!(matches!(result, JsonScanValue::Value(Value::Str(value)) if &*value == "selected"));

    let result = scan_json(chunks, "$", 64).await;
    assert!(matches!(
        result,
        JsonScanValue::Value(Value::Str(value)) if &*value == r#"{"a.b":[0,{"value":"selected"}]}"#
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn owned_json_path_scan_rejects_duplicates_and_preserves_limits() {
    let path = Arc::new(DefiniteJsonPath::parse("$.value").unwrap());
    let result = JsonPathScanner::scan_owned(Arc::from(r#"{"value":"old","value":"new"}"#), path.clone(), 8)
        .await
        .unwrap();
    assert!(matches!(result, JsonScanValue::Missing));

    let result = JsonPathScanner::scan_owned(Arc::from(r#"{"value":"too long for limit"}"#), path.clone(), 8)
        .await
        .unwrap();
    assert!(matches!(result, JsonScanValue::TooLong));

    let result = JsonPathScanner::scan_owned(Arc::from(r#"{"value":1} trailing"#), path, 8)
        .await
        .unwrap();
    assert!(matches!(result, JsonScanValue::Missing));
}

async fn scan_json_select(
    input: &[&[u8]],
    entries: &[(&str, &str)],
    limit: usize,
) -> (Arc<JsonSelectPlan>, Vec<JsonScanValue>) {
    let plan = Arc::new(JsonSelectPlan::new(entries.iter().map(|(name, path)| {
        (
            (*name).to_string(),
            DefiniteJsonPath::parse(path).expect("test path should be valid"),
        )
    })));
    let values = JsonSelectScanner::new(Arc::clone(&plan), limit).scan(ChunksReader::new(input));
    (plan, values)
}

fn selected<'a>(plan: &JsonSelectPlan, values: &'a [JsonScanValue], name: &str) -> &'a JsonScanValue {
    let (_, capture) = plan
        .outputs()
        .iter()
        .find(|(output, _)| output.as_ref() == name)
        .expect("output should exist");
    &values[*capture]
}

#[tokio::test]
async fn json_rejects_duplicate_parents_across_chunks() {
    let result = scan_json(
        &[br#"{"a":{"b":"old"},"a":{"b":"ne"# as &[u8], br#"w"},"tail":true}"#],
        "$.a.b",
        32,
    )
    .await;
    assert!(matches!(result, JsonScanValue::Missing));
}

#[tokio::test]
async fn duplicate_after_oversized_value_invalidates_document() {
    let result = scan_json(&[br#"{"a":"far too large","a":"ok"}"#], "$.a", 2).await;
    assert!(matches!(result, JsonScanValue::Missing));
}

#[tokio::test]
async fn json_float_scalar_preserves_json_number_format() {
    for (input, expected) in [(br#"{"n":1.0}"# as &[u8], "1.0"), (br#"{"n":-0.0}"# as &[u8], "-0.0")] {
        let result = scan_json(&[input], "$.n", 16).await;
        assert!(matches!(result, JsonScanValue::Value(Value::Str(value)) if &*value == expected));
    }
}

#[tokio::test]
async fn selected_json_preserves_float_number_format() {
    let result = scan_json(&[br#"{"selected":{"n":1.0,"z":-0.0}}"#], "$.selected", 32).await;
    assert!(matches!(result, JsonScanValue::Value(Value::Str(value)) if &*value == r#"{"n":1.0,"z":-0.0}"#));
}

#[tokio::test]
async fn nested_duplicate_path_invalidates_document() {
    let result = scan_json(&[br#"{"a":{"b":"far too large","b":"ok"}}"#], "$.a.b", 2).await;
    assert!(matches!(result, JsonScanValue::Missing));
}

#[tokio::test]
async fn selected_object_rejects_duplicates() {
    let result = scan_json(
        &[br#"{"selected":{"k":"far too large","k":"ok","a":1}}"#],
        "$.selected",
        20,
    )
    .await;
    assert!(matches!(result, JsonScanValue::Missing));
}

#[tokio::test]
async fn selected_object_rejects_duplicates_after_two_overflowed_keys() {
    let result = scan_json(
        &[br#"{"selected":{"a":"far too large for limit","b":"also far too large","a":"x","b":"y"}}"#],
        "$.selected",
        20,
    )
    .await;
    assert!(matches!(result, JsonScanValue::Missing));
}

#[tokio::test]
async fn invalid_json_returns_missing() {
    assert!(matches!(
        scan_json(&[br#"{"a":1} trailing"#], "$.a", 16).await,
        JsonScanValue::Missing
    ));
}

#[tokio::test]
async fn json_select_scanner_retains_plan_until_owned_captures_are_complete() {
    let plan = Arc::new(JsonSelectPlan::new(
        [
            ("parent", "$.items[0]"),
            ("name", "$.items[0].name"),
            ("second", "$.items[1]"),
        ]
        .into_iter()
        .map(|(name, path)| (name.to_string(), DefiniteJsonPath::parse(path).unwrap())),
    ));
    let captures: Vec<_> = plan.outputs().iter().map(|(_, capture)| *capture).collect();
    let weak = Arc::downgrade(&plan);
    let scanner = JsonSelectScanner::new(Arc::clone(&plan), 128);
    drop(plan);
    assert!(weak.upgrade().is_some());
    let values = scanner.scan(ChunksReader::new(&[br#"{"items":[{"name":"al"#, br#"ice"},7]}"#]));
    assert!(weak.upgrade().is_none());
    assert!(matches!(
        &values[captures[0]],
        JsonScanValue::Value(Value::Str(value)) if value.as_ref() == r#"{"name":"alice"}"#
    ));
    assert!(matches!(
        &values[captures[1]],
        JsonScanValue::Value(Value::Str(value)) if value.as_ref() == "alice"
    ));
    assert!(matches!(&values[captures[2]], JsonScanValue::Value(Value::Int(7))));
}

#[tokio::test]
async fn json_select_shares_prefixes_and_duplicate_paths_across_chunks() {
    let (plan, values) = scan_json_select(
        &[
            br#"{"user":{"id":7,"na"# as &[u8],
            br#"me":"alice"},"items":[true,false]}"#,
        ],
        &[
            ("user", "$.user"),
            ("id", "$.user.id"),
            ("id_alias", "$.user.id"),
            ("second", "$.items[1]"),
        ],
        128,
    )
    .await;

    assert!(matches!(
        selected(&plan, &values, "user"),
        JsonScanValue::Value(Value::Str(value)) if &**value == r#"{"id":7,"name":"alice"}"#
    ));
    assert!(matches!(
        selected(&plan, &values, "id"),
        JsonScanValue::Value(Value::Int(7))
    ));
    assert!(matches!(
        selected(&plan, &values, "id_alias"),
        JsonScanValue::Value(Value::Int(7))
    ));
    assert!(matches!(
        selected(&plan, &values, "second"),
        JsonScanValue::Value(Value::Bool(false))
    ));
}

#[tokio::test]
async fn json_select_root_and_descendant_share_one_parse() {
    let (plan, values) = scan_json_select(&[br#"{"id":7,"name":"alice"}"#], &[("root", "$"), ("id", "$.id")], 64).await;

    assert!(matches!(
        selected(&plan, &values, "root"),
        JsonScanValue::Value(Value::Str(value)) if &**value == r#"{"id":7,"name":"alice"}"#
    ));
    assert!(matches!(
        selected(&plan, &values, "id"),
        JsonScanValue::Value(Value::Int(7))
    ));
}

#[tokio::test]
async fn json_select_integer_captures_preserve_parent_encoding_limits() {
    for value in [i64::MIN, -1, 0, 1, i64::MAX] {
        let input = format!(r#"{{"n":{value}}}"#);
        let (plan, values) = scan_json_select(&[input.as_bytes()], &[("number", "$.n")], 0).await;
        assert!(matches!(
            selected(&plan, &values, "number"),
            JsonScanValue::Value(Value::Int(actual)) if *actual == value
        ));

        for limit in [input.len() - 1, input.len()] {
            let (plan, values) =
                scan_json_select(&[input.as_bytes()], &[("root", "$"), ("number", "$.n")], limit).await;
            assert!(matches!(
                selected(&plan, &values, "number"),
                JsonScanValue::Value(Value::Int(actual)) if *actual == value
            ));
            if limit == input.len() {
                assert!(matches!(
                    selected(&plan, &values, "root"),
                    JsonScanValue::Value(Value::Str(actual)) if actual.as_ref() == input
                ));
            } else {
                assert!(matches!(selected(&plan, &values, "root"), JsonScanValue::TooLong));
            }
        }
    }
}

#[tokio::test]
async fn json_select_preserves_existing_non_i64_number_conversion() {
    let (plan, values) = scan_json_select(
        &[br#"{"float":1.5,"big":18446744073709551615}"#],
        &[("float", "$.float"), ("big", "$.big")],
        64,
    )
    .await;

    assert!(matches!(
        selected(&plan, &values, "float"),
        JsonScanValue::Value(Value::Str(value)) if &**value == "1.5"
    ));
    assert!(matches!(
        selected(&plan, &values, "big"),
        JsonScanValue::Value(Value::Str(value)) if &**value == "18446744073709551615"
    ));
}

#[tokio::test]
async fn oversized_parent_still_scans_selected_descendants() {
    let (plan, values) = scan_json_select(
        &[br#"{"large":{"padding":"too long","target":7}}"#],
        &[("large", "$.large"), ("target", "$.large.target")],
        8,
    )
    .await;

    assert!(matches!(selected(&plan, &values, "large"), JsonScanValue::TooLong));
    assert!(matches!(
        selected(&plan, &values, "target"),
        JsonScanValue::Value(Value::Int(7))
    ));
}

#[test]
fn bounded_map_caps_retained_entries_when_the_aggregate_overflows() {
    let mut output = BoundedMapAccumulator::new(24);
    output
        .insert("first".to_string(), BoundedJson::from_bytes(24, br#""12345678""#))
        .unwrap();
    assert!(!output.entries.is_empty());

    output
        .insert("second".to_string(), BoundedJson::from_bytes(24, br#""12345678""#))
        .unwrap();
    assert!(output.is_oversized());
    assert!(output.rendered_len <= output.limit);
    assert!(output.entries.values().map(|value| value.bytes.len()).sum::<usize>() <= output.limit);
    assert!(output.finish().unwrap().oversized);
}

#[test]
fn bounded_map_tracks_rendered_length_and_commas() {
    let mut output = BoundedMapAccumulator::new(15);
    output.insert("b", BoundedJson::from_bytes(15, b"2")).unwrap();
    output.insert("a", BoundedJson::from_bytes(15, b"333")).unwrap();
    assert_eq!(output.finish().unwrap().bytes, br#"{"a":333,"b":2}"#);
}

#[test]
fn bounded_map_overlong_key_is_irreversible() {
    let mut output = BoundedMapAccumulator::new(8);
    output
        .insert("key-too-long".to_string(), BoundedJson::from_bytes(8, b"1"))
        .unwrap();
    assert!(output.irreversible_oversize);
    assert!(output.entries.is_empty());
}

#[test]
fn bounded_integer_encoding_matches_decimal_text_at_limits() {
    fn check(actual: BoundedJson, text: &str, limit: usize) {
        let expected = BoundedJson::from_bytes(limit, text.as_bytes());
        assert_eq!(actual.bytes, expected.bytes);
        assert_eq!(actual.oversized, expected.oversized);
        assert_eq!(actual.bytes.capacity(), expected.bytes.capacity());
        if expected.oversized {
            assert!(matches!(actual.into_scan_value(), JsonScanValue::TooLong));
        } else {
            assert!(matches!(
                actual.into_scan_value(),
                JsonScanValue::Value(Value::Str(value)) if value.as_ref() == text
            ));
        }
    }

    for value in [i64::MIN, -1, 0, 1, i64::MAX] {
        let text = value.to_string();
        for limit in [0, text.len() - 1, text.len(), text.len() + 1] {
            let actual = BoundedVisitor {
                limit,
                budget: &KeyBudget::default(),
            }
            .visit_i64::<serde_json::Error>(value)
            .unwrap();
            check(actual, &text, limit);
        }
    }
    for value in [0, 1, i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX] {
        let text = value.to_string();
        for limit in [0, text.len() - 1, text.len(), text.len() + 1] {
            let actual = BoundedVisitor {
                limit,
                budget: &KeyBudget::default(),
            }
            .visit_u64::<serde_json::Error>(value)
            .unwrap();
            check(actual, &text, limit);
        }
    }
}

#[test]
fn json_encoding_is_counted_and_written_without_expanded_temporaries() {
    let key = "quote\" slash\\ control\u{0001} café";
    let expected = serde_json::to_vec(key).unwrap();
    let mut count = CountingWriter::default();
    serde_json::to_writer(&mut count, &key).unwrap();
    assert_eq!(count.len, expected.len());

    let raw = "\0".repeat(32);
    let mut bounded = BoundedJson::new(16);
    serde_json::to_writer(&mut bounded, &raw.as_str()).unwrap();
    assert!(bounded.oversized);
    assert!(bounded.bytes.is_empty());
    assert!(bounded.bytes.capacity() <= bounded.limit);

    let mut map = BoundedMapAccumulator::new(16);
    map.insert(raw, BoundedJson::from_bytes(16, b"1")).unwrap();
    assert!(map.irreversible_oversize);
    assert!(map.entries.is_empty());
}

#[test]
fn borrowed_json_capture_matches_consuming_conversion_without_mutating_source() {
    for bytes in [b"".as_slice(), b"{}", "\"é\"".as_bytes(), &[0xff], &[b'a', 0xe2, 0x82]] {
        for limit in [0, bytes.len().saturating_sub(1), bytes.len(), 64] {
            let bounded = BoundedJson::from_bytes(limit, bytes);
            let original = bounded.bytes.clone();
            let oversized = bounded.oversized;
            let expected = BoundedJson::from_bytes(limit, bytes).into_scan_value();
            let first = bounded.to_scan_value();
            let second = bounded.to_scan_value();
            assert_eq!(bounded.bytes, original);
            assert_eq!(bounded.oversized, oversized);
            drop(bounded);
            for actual in [first, second] {
                match (&actual, &expected) {
                    (JsonScanValue::Value(actual), JsonScanValue::Value(expected)) => assert_eq!(actual, expected),
                    (JsonScanValue::Missing, JsonScanValue::Missing)
                    | (JsonScanValue::TooLong, JsonScanValue::TooLong) => {}
                    _ => panic!("capture conversion differs for {bytes:?} at limit {limit}"),
                }
            }
        }
    }
}

#[tokio::test]
async fn json_select_retains_parent_encoding_after_capturing_nested_container() {
    let (plan, values) = scan_json_select(&[br#"{"a":{"x":1}}"#], &[("root", "$"), ("nested", "$.a")], 64).await;
    assert!(matches!(
        selected(&plan, &values, "root"),
        JsonScanValue::Value(Value::Str(value)) if &**value == r#"{"a":{"x":1}}"#
    ));
    assert!(matches!(
        selected(&plan, &values, "nested"),
        JsonScanValue::Value(Value::Str(value)) if &**value == r#"{"x":1}"#
    ));
}

#[test]
fn selected_map_keys_reuse_the_bounded_plan_key() {
    let plan = JsonSelectPlan::new([("value".to_string(), DefiniteJsonPath::parse("$.selected").unwrap())]);
    let (canonical, _) = plan.root.members.get_key_value("selected").unwrap();
    let budget = KeyBudget::default();
    let mut keys = ObjectKeys::new(&budget, Some(&plan.root));
    let mut deserializer = serde_json::Deserializer::from_str(r#""selected""#);
    let key = (&mut keys).deserialize(&mut deserializer).unwrap();
    assert!(Arc::ptr_eq(canonical, &key));
}

#[tokio::test]
async fn decoded_duplicates_in_unselected_and_captured_subtrees_invalidate_the_document() {
    for json in [
        r#"{"a":1,"\u0061":2}"#,
        r#"{"a":1,"b":2,"c":3,"\u0062":4}"#,
        r#"{"a":1,"tail":[{"b":1,"\u0062":2}]}"#,
        r#"{"a":[{"b":1,"b":2}]}"#,
        r#"{"a":["longer than limit",{"b":1,"b":2}]}"#,
        r#"{"a":{"longer than limit":{"b":1,"b":2}}}"#,
    ] {
        let chunks = &[json.as_bytes()];
        assert!(matches!(scan_json(chunks, "$.a", 8).await, JsonScanValue::Missing));
        let (_, values) = scan_json_select(chunks, &[("a", "$.a"), ("b", "$.a[0].b")], 8).await;
        assert!(values.iter().all(|v| matches!(v, JsonScanValue::Missing)));
    }
}

#[tokio::test]
async fn unselected_values_still_obey_number_and_nesting_limits() {
    for tail in ["1e400".to_owned(), format!("{}0{}", "[".repeat(127), "]".repeat(127))] {
        let json = format!(r#"{{"a":1,"tail":{tail}}}"#);
        let chunks = &[json.as_bytes()];
        assert!(matches!(scan_json(chunks, "$.a", 8).await, JsonScanValue::Missing));
        let (_, values) = scan_json_select(chunks, &[("a", "$.a")], 8).await;
        assert!(matches!(values[0], JsonScanValue::Missing));
    }
}

#[tokio::test]
async fn key_budget_is_shared_by_open_objects_and_released_between_siblings() {
    let name = "x".repeat(JSON_KEY_BUDGET - 2 * KEY_ENTRY_CHARGE - 1);
    let valid = format!(r#"{{"a":[{{"{name}":1}},{{"{name}":2}}]}}"#);
    assert!(matches!(
        scan_json(&[valid.as_bytes()], "$.a[1]", 8).await,
        JsonScanValue::TooLong
    ));
    let over = format!(r#"{{"a":{{"{name}x":1}}}}"#);
    assert!(matches!(
        scan_json(&[over.as_bytes()], "$.a", 8).await,
        JsonScanValue::KeyLimit
    ));
    let (_, values) = scan_json_select(&[over.as_bytes()], &[("a", "$.a")], 8).await;
    assert!(matches!(values[0], JsonScanValue::KeyLimit));

    // Both the first key and later keys take precedence over a full budget.
    for repeated in ["a", "b"] {
        let json = format!(
            r#"{{"a":1,"b":2,"{}":3,"{repeated}":4}}"#,
            &name[..name.len() - KEY_ENTRY_CHARGE - 1]
        );
        assert!(matches!(
            scan_json(&[json.as_bytes()], "$.a", 8).await,
            JsonScanValue::Missing
        ));
    }
}

#[tokio::test]
async fn oversized_selected_array_still_scans_later_selected_indices() {
    let (plan, values) = scan_json_select(
        &[br#"["far too large",{"nested":"also too large"},7]"#],
        &[("root", "$"), ("third", "$[2]")],
        8,
    )
    .await;

    assert!(matches!(selected(&plan, &values, "root"), JsonScanValue::TooLong));
    assert!(matches!(
        selected(&plan, &values, "third"),
        JsonScanValue::Value(Value::Int(7))
    ));
}

#[tokio::test]
async fn json_select_duplicate_parent_discards_the_complete_subtree() {
    let (plan, values) = scan_json_select(
        &[br#"{"a":{"b":"old"},"a":{}}"#],
        &[("parent", "$.a"), ("child", "$.a.b")],
        64,
    )
    .await;
    assert!(matches!(selected(&plan, &values, "parent"), JsonScanValue::Missing));
    assert!(matches!(selected(&plan, &values, "child"), JsonScanValue::Missing));
}

#[tokio::test]
async fn json_select_duplicate_discards_oversized_capture() {
    let (plan, values) = scan_json_select(&[br#"{"a":"far too large","a":"ok"}"#], &[("value", "$.a")], 2).await;
    assert!(matches!(selected(&plan, &values, "value"), JsonScanValue::Missing));
}

#[tokio::test]
async fn json_select_enforces_aggregate_limit() {
    let (plan, values) = scan_json_select(&[br#"{"a":"1234","b":"1234"}"#], &[("a", "$.a"), ("b", "$.b")], 5).await;

    assert!(matches!(
        selected(&plan, &values, "a"),
        JsonScanValue::Value(Value::Str(value)) if &**value == "1234"
    ));
    assert!(matches!(selected(&plan, &values, "b"), JsonScanValue::TooLong));
}

#[tokio::test]
async fn invalid_json_discards_every_json_select_capture() {
    let (plan, values) = scan_json_select(&[br#"{"a":1,"b":2} trailing"#], &[("a", "$.a"), ("b", "$.b")], 64).await;
    assert!(matches!(selected(&plan, &values, "a"), JsonScanValue::Missing));
    assert!(matches!(selected(&plan, &values, "b"), JsonScanValue::Missing));
}

async fn spilled_body(body: &[u8]) -> std::sync::Arc<crate::request_body::BodyStorageView> {
    use pingora_core::protocols::http::RequestBodyBuffer;
    let (mut storage, view) = crate::request_body::BodyStorage::new(1, body.len() as u64);
    storage.write(&bytes::Bytes::copy_from_slice(body)).await.unwrap();
    storage.finish().await.unwrap();
    view
}

#[tokio::test]
async fn owned_json_burst_and_spilled_scan_keep_independent_results() {
    let view = spilled_body(br#"{"value":"disk"}"#).await;
    let path = Arc::new(DefiniteJsonPath::parse("$.value").unwrap());
    let mut scans = tokio::task::JoinSet::new();
    for i in 0..64 {
        let path = path.clone();
        scans.spawn(async move {
            let input = format!(r#"{{"value":"{i}"}}"#);
            let result = JsonPathScanner::scan_owned(input.into(), path, 2).await.unwrap();
            assert!(matches!(result, JsonScanValue::Value(Value::Str(s)) if *s == i.to_string()));
        });
    }
    let (disk, duplicate, overflow) = tokio::join!(
        view.scan_read(JsonPathScanner::new(path.clone(), 4), u64::MAX),
        JsonPathScanner::scan_owned(Arc::from(r#"{"value":1,"val\u0075e":2}"#), path.clone(), 4),
        JsonPathScanner::scan_owned(Arc::from(r#"{"value":"extra"}"#), path, 4),
    );
    assert!(matches!(disk.unwrap().value, JsonScanValue::Value(Value::Str(s)) if &*s == "disk"));
    assert!(matches!(duplicate.unwrap(), JsonScanValue::Missing));
    assert!(matches!(overflow.unwrap(), JsonScanValue::TooLong));
    while let Some(result) = scans.join_next().await {
        result.unwrap();
    }
}

#[tokio::test]
async fn json_path_scan_over_spilled_storage_keeps_budget_and_validation_policy() {
    let path = Arc::new(DefiniteJsonPath::parse("$.tail").unwrap());
    let mut body = br#"{"pad":""#.to_vec();
    body.resize(body.len() + 200 * 1024, b'x');
    body.extend_from_slice(br#"","tail":"end"}"#);
    let view = spilled_body(&body).await;

    let result = view
        .scan_read(JsonPathScanner::new(Arc::clone(&path), 16), u64::MAX)
        .await
        .unwrap();
    assert!(matches!(result.value, JsonScanValue::Value(Value::Str(value)) if &*value == "end"));
    assert_eq!(result.bytes_scanned, body.len() as u64);

    // Exhausting the budget mid-document is an error, not a Missing value.
    let limit = 100 * 1024;
    assert_eq!(
        view.scan_read(JsonPathScanner::new(Arc::clone(&path), 16), limit)
            .await
            .err(),
        Some(BodyOperationError::ScanLimitExceeded { limit })
    );

    // Truncated spilled JSON is a successful Missing scan.
    let truncated = spilled_body(&body[..body.len() - 2]).await;
    let result = truncated
        .scan_read(JsonPathScanner::new(path, 16), u64::MAX)
        .await
        .unwrap();
    assert!(matches!(result.value, JsonScanValue::Missing));
}
