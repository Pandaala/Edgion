use super::*;
use jiff::SignedDuration;
use std::collections::BTreeMap;

fn now() -> Timestamp {
    "2026-05-18T12:00:00Z".parse().unwrap()
}

#[test]
fn age_seconds_under_60() {
    let creation = now() - SignedDuration::from_secs(5);
    assert_eq!(format_age(Some(creation), now()), "5s");
}

#[test]
fn age_exactly_60s_rolls_to_1m() {
    let creation = now() - SignedDuration::from_secs(60);
    assert_eq!(format_age(Some(creation), now()), "1m");
}

#[test]
fn age_minutes_under_60() {
    let creation = now() - SignedDuration::from_mins(45);
    assert_eq!(format_age(Some(creation), now()), "45m");
}

#[test]
fn age_exactly_3600s_rolls_to_1h() {
    let creation = now() - SignedDuration::from_secs(3600);
    assert_eq!(format_age(Some(creation), now()), "1h");
}

#[test]
fn age_hours_under_24() {
    let creation = now() - SignedDuration::from_hours(5);
    assert_eq!(format_age(Some(creation), now()), "5h");
}

#[test]
fn age_exactly_86400s_rolls_to_1d() {
    let creation = now() - SignedDuration::from_secs(86400);
    assert_eq!(format_age(Some(creation), now()), "1d");
}

#[test]
fn age_days() {
    let creation = now() - SignedDuration::from_hours(7 * 24);
    assert_eq!(format_age(Some(creation), now()), "7d");
}

#[test]
fn age_none_is_unknown() {
    assert_eq!(format_age(None, now()), "<unknown>");
}

#[test]
fn age_negative_duration_is_unknown() {
    let creation = now() + SignedDuration::from_secs(10);
    assert_eq!(format_age(Some(creation), now()), "<unknown>");
}

#[test]
fn wide_secret_rows_distinguish_hidden_labels_from_empty_maps() {
    use serde_json::json;
    for row in [
        json!({"kind":"Secret","redacted":true,"metadata":{"resourceVersion":"42"}}),
        json!({"kind":"Secret","metadata":{"resourceVersion":"42"}}),
        json!({"redacted":true,"metadata":{"resourceVersion":"42"}}),
    ] {
        assert_eq!(display_labels(&row), "[redacted]");
        assert_eq!(extract_resource_version(&row), "42");
    }
    assert_eq!(
        display_labels(&json!({"kind":"Secret","metadata":{"labels":{"team":"example"}}})),
        "team=example"
    );
    assert_eq!(display_labels(&json!({"kind":"ConfigMap","metadata":{}})), "<none>");
    assert_eq!(display_labels(&json!({"kind":"ConfigMap","redacted":true})), "<none>");
}

#[test]
fn labels_empty_returns_none_marker() {
    let labels: BTreeMap<String, String> = BTreeMap::new();
    assert_eq!(format_labels(&labels), "<none>");
}

#[test]
fn labels_single_pair() {
    let mut labels = BTreeMap::new();
    labels.insert("app".to_string(), "edgion".to_string());
    assert_eq!(format_labels(&labels), "app=edgion");
}

#[test]
fn labels_multiple_pairs_sorted() {
    let mut labels = BTreeMap::new();
    labels.insert("zone".to_string(), "us-east".to_string());
    labels.insert("app".to_string(), "edgion".to_string());
    labels.insert("env".to_string(), "prod".to_string());
    // BTreeMap sorts: app < env < zone
    assert_eq!(format_labels(&labels), "app=edgion,env=prod,zone=us-east");
}
