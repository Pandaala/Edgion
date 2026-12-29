use super::*;
use serde_json::{json, Value};

#[test]
fn resource_node_allowance_keeps_the_other_parser_limits() {
    let base = options().budget.unwrap();
    let resource = resource_options().budget.unwrap();
    assert_eq!(base.max_nodes, 250_000);
    assert_eq!(resource.max_nodes, 1_000_000);
    assert_eq!(resource.max_events, 1_000_000);
    assert_eq!(resource.max_depth, base.max_depth);
    assert_eq!(resource.max_aliases, base.max_aliases);
    assert_eq!(resource.max_total_scalar_bytes, base.max_total_scalar_bytes);
    assert_eq!(resource.max_recorded_anchor_bytes, base.max_recorded_anchor_bytes);
}

#[test]
fn scalar_spelling_and_literal_merge_keys_survive_resource_decoding() {
    let doc = "base: &base {enabled: true}\nspec: {<<: *base, on: off, id: 0012, token: 1_200}";
    let expected = json!({"base": {"enabled": true}, "spec": {"<<": {"enabled": true}, "on": "off", "id": "0012", "token": "1_200"}});
    assert_eq!(from_str::<Value>(doc).unwrap(), expected);
    assert_eq!(from_slice::<Value>(doc.as_bytes()).unwrap(), expected);
    assert_eq!(from_multiple::<Value>(doc).unwrap(), vec![expected]);
    assert!(from_str::<bool>("yes").is_err());
    assert_eq!(from_str::<String>("!!binary YWJj").unwrap(), "YWJj");
}

#[test]
fn scalar_types_are_checked_inside_optional_sequences_and_enum_variants() {
    #[derive(Deserialize)]
    enum Policy {
        Enabled { flags: Option<Vec<bool>>, limit: u16 },
    }
    let input = "Enabled: {flags: [true], limit: 42}";
    let Policy::Enabled { flags, limit } = from_str(input).unwrap();
    assert_eq!(flags, Some(vec![true]));
    assert_eq!(limit, 42);
    for invalid in [
        input.replace("true", "'true'"),
        input.replace("42", "4_2"),
        input.replace("42", "'42'"),
    ] {
        assert!(from_str::<Policy>(&invalid).is_err());
        assert!(from_slice::<Policy>(invalid.as_bytes()).is_err());
        assert!(from_multiple::<Policy>(&invalid).is_err());
    }
}

#[test]
fn manifest_checks_mapping_keys_as_written() {
    assert_eq!(document("{0x10: a, 16: b}").unwrap(), json!({"0x10":"a", "16":"b"}));
    assert!(document("- headers: {8080: a, '8080': b}").is_err());
    assert!(document(r#"{"metadata":{"name":"a","name":"b"}}"#).is_err());
    assert!(document("id: 18446744073709551616").is_err());
    assert_eq!(
        document("id: '18446744073709551616'").unwrap()["id"],
        "18446744073709551616"
    );
}

#[test]
fn manifest_integer_range_follows_scalar_tag_resolution() {
    let huge = "18446744073709551617";
    for tag in ["!Count", "!<tag:example.org,2026:count>"] {
        assert!(document(&format!("id: {tag} {huge}")).is_err());
        assert!(document(&format!("id: {tag} -9223372036854775809")).is_err());
        assert_eq!(document(&format!("id: {tag} 42")).unwrap()["id"], 42);
        assert_eq!(document(&format!("id: {tag} '{huge}'")).unwrap()["id"], huge);
    }
    for tag in ["!", "!!str", "!str", "!!binary", "!<tag:yaml.org,2002:str>"] {
        assert_eq!(document(&format!("id: {tag} {huge}")).unwrap()["id"], huge);
    }
    for tag in ["!!float", "!float", "!<tag:yaml.org,2002:float>"] {
        assert!(document(&format!("id: {tag} {huge}")).unwrap()["id"].is_f64());
    }
    assert!(document(&format!("!Count {huge}: key")).is_ok());
    assert!(document(&format!("&key !Count {huge}: *key")).is_err());
}

#[test]
fn duplicate_keys_and_extra_documents_fail_without_source_diagnostics() {
    for input in [
        "token: private-sentinel\ntoken: other",
        "token: private-sentinel\n---\nother: true",
    ] {
        let error = from_str::<Value>(input).unwrap_err();
        assert!(!error.to_string().contains("private-sentinel"));
        assert!(diagnostic(&error).starts_with("invalid YAML at line "));
    }
    let error = from_str::<u16>("private-sentinel").unwrap_err();
    assert!(!diagnostic(&error).contains("private-sentinel"));
}

#[test]
fn document_list_checks_shape_and_reports_root_position() {
    let error = document_list("not-a-list").unwrap_err();
    assert_eq!(error.location().map(|p| (p.line(), p.column())), Some((1, 1)));
    assert!(document_list("- {8080: first, '8080': second}").is_err());
    assert_eq!(document_list("- name: value").unwrap(), vec![json!({"name":"value"})]);
}
