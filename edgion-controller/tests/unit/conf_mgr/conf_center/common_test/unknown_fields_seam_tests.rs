use super::parse_resource_content;
use edgion_resources::prelude_resources::{EdgionConfigData, EdgionPlugins, EdgionStreamPlugins, HTTPRoute, LinkSys};

const TYPO_PLUGINS: &str = r#"
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: typo-plugins
  namespace: default
spec:
  requestPlugins:
    - type: IpRestriction
      config:
        defaultAction: allow
        denyRefss: []
"#;

const CLEAN_PLUGINS: &str = r#"
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: clean-plugins
  namespace: default
spec:
  requestPlugins:
    - type: IpRestriction
      config:
        defaultAction: allow
        denyRefs: []
"#;

const TYPO_STREAM_PLUGINS: &str = r#"
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: typo-stream-plugins
  namespace: default
spec:
  plugins:
    - type: IpRestriction
      config:
        defaultAction: allow
        denyRefss: []
"#;

const TYPO_CONFIG_DATA: &str = r#"
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: typo-config-data
  namespace: default
spec:
  data:
    type: IpList
    config:
      items:
        - name: office
          cidrs: []
          cidrz: [10.0.0.0/8]
"#;

const TYPO_PROXY_PROTOCOL_CONFIG_DATA: &str = r#"
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: proxy-policy
  namespace: default
spec:
  data:
    type: ProxyProtocolTrust
    config:
      mode: required
      typo: true
"#;

const TYPO_LINK_SYS: &str = r#"
apiVersion: edgion.io/v1
kind: LinkSys
metadata:
  name: typo-redis
  namespace: default
spec:
  type: redis
  config:
    endpoints: [redis://127.0.0.1:6379]
    timeout:
      connect: 3s
      conect: 20
"#;

#[test]
fn edgion_plugins_typo_populates_unknown_fields_with_exact_path() {
    let parsed: EdgionPlugins = parse_resource_content(TYPO_PLUGINS).expect("well-formed aside from the typo");
    assert_eq!(
        parsed.spec.unknown_fields,
        vec!["requestPlugins[0].config.denyRefss".to_string()]
    );
}

#[test]
fn response_stage_loader_reports_removed_keys_without_discarding_canonical_arrays() {
    for (old, current) in [
        ("upstreamResponseFilterPlugins", "responseHeaderPlugins"),
        ("upstreamResponseBodyFilterPlugins", "responseBodyPlugins"),
        ("upstreamResponsePlugins", "asyncResponsePlugins"),
    ] {
        for (removed, canonical) in [(true, false), (true, true), (false, true)] {
            let mut raw = CLEAN_PLUGINS.to_string();
            if removed {
                raw.push_str(&format!("  {old}: []\n"));
            }
            if canonical {
                raw.push_str(&format!("  {current}: []\n"));
            }
            let parsed: EdgionPlugins = parse_resource_content(&raw).unwrap();
            if removed {
                assert_eq!(parsed.spec.unknown_fields, [old]);
            } else {
                assert!(parsed.spec.unknown_fields.is_empty());
            }
            let spec = serde_json::to_value(&parsed.spec).unwrap();
            assert!(spec.get(old).is_none());
            assert_eq!(spec.get(current).is_some(), canonical);
        }
    }
}

#[test]
fn edgion_plugins_clean_document_yields_no_findings() {
    let parsed: EdgionPlugins = parse_resource_content(CLEAN_PLUGINS).expect("clean document must parse");
    assert!(parsed.spec.unknown_fields.is_empty());
}

#[test]
fn edgion_stream_plugins_typo_populates_unknown_fields_with_exact_path() {
    let parsed: EdgionStreamPlugins =
        parse_resource_content(TYPO_STREAM_PLUGINS).expect("well-formed aside from the typo");
    assert_eq!(
        parsed.spec.unknown_fields,
        vec!["plugins[0].config.denyRefss".to_string()]
    );
}

#[test]
fn edgion_stream_plugins_clean_document_yields_no_findings() {
    let clean = TYPO_STREAM_PLUGINS.replace("denyRefss", "denyRefs");
    let parsed: EdgionStreamPlugins = parse_resource_content(&clean).expect("clean document must parse");
    assert!(parsed.spec.unknown_fields.is_empty());
}

#[test]
fn edgion_config_data_typo_populates_unknown_fields_with_exact_path() {
    let parsed: EdgionConfigData = parse_resource_content(TYPO_CONFIG_DATA).expect("well-formed aside from the typo");
    assert_eq!(
        parsed.spec.unknown_fields,
        vec!["data.config.items[0].cidrz".to_string()]
    );
}

#[test]
fn config_data_strict_active_survives_exhausted_unknown_field_walk() {
    use edgion_resources::resources::edgion_plugins::plugin_configs::MAX_JSON_INSTANCE_NODES;
    use serde_json::json;

    let mut spec = serde_json::Map::new();
    for index in 0..MAX_JSON_INSTANCE_NODES {
        spec.insert(format!("a{index}"), json!(true));
    }
    spec.insert("active".into(), json!("low"));
    spec.insert("enable".into(), json!(true));
    spec.insert(
        "data".into(),
        json!({"type":"WafPolicy","config":{
            "defaultProfile":"low","profiles":{"low":{"bundleRefs":[{"name":"base"}]}}
        }}),
    );
    let doc = json!({"apiVersion":"edgion.io/v1","kind":"EdgionConfigData",
        "metadata":{"name":"policy","namespace":"default"},"spec":spec});
    let parsed: EdgionConfigData = parse_resource_content(&doc.to_string()).unwrap();
    assert!(!parsed.spec.enable);
    assert_eq!(
        parsed.validate_pre_parse(),
        ["Remove the unsupported field spec.active"]
    );
    let fields = &parsed.spec.unknown_fields;
    assert!(fields.len() <= MAX_JSON_INSTANCE_NODES as usize);
    assert!(fields.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(fields.last().unwrap(), "active");
}

#[test]
fn proxy_protocol_config_data_typo_parses_and_is_fatal() {
    let parsed: EdgionConfigData = parse_resource_content(TYPO_PROXY_PROTOCOL_CONFIG_DATA)
        .expect("ProxyProtocolTrust typo must remain loadable for status reporting");
    assert_eq!(parsed.spec.unknown_fields, ["data.config.typo"]);
    assert_eq!(
        parsed.validate_pre_parse(),
        ["ProxyProtocolTrust invalid: policy validation failed"]
    );
}

#[test]
fn edgion_config_data_misc_payload_remains_open() {
    let misc = TYPO_CONFIG_DATA.replace(
            "type: IpList\n    config:\n      items:\n        - name: office\n          cidrs: []\n          cidrz: [10.0.0.0/8]",
            "type: Misc\n    config:\n      vendor:\n        arbitrary: [1, 2, 3]",
        );
    let parsed: EdgionConfigData = parse_resource_content(&misc).expect("Misc must accept arbitrary JSON");
    assert!(parsed.spec.unknown_fields.is_empty());
}

#[test]
fn link_sys_typo_populates_unknown_fields_with_exact_path() {
    let parsed: LinkSys = parse_resource_content(TYPO_LINK_SYS).expect("well-formed aside from the typo");
    assert_eq!(parsed.spec.unknown_fields, ["config.timeout.conect"]);
}

#[test]
fn link_sys_clean_and_removed_webhook_fields_report_findings() {
    let clean = TYPO_LINK_SYS.replace("      conect: 20\n", "");
    let parsed: LinkSys = parse_resource_content(&clean).expect("clean LinkSys must parse");
    assert!(parsed.spec.unknown_fields.is_empty());

    let webhook = r#"
apiVersion: edgion.io/v1
kind: LinkSys
metadata: {name: legacy-webhook, namespace: default}
spec:
  type: webhook
  config:
    target: {kind: Service, name: resolver, port: 8080}
    auth: {vendor: {arbitrary: true}}
    defaultHeaders: {X-Legacy: {arbitrary: true}}
    requestMethod: {arbitrary: true}
"#;
    let parsed: LinkSys = parse_resource_content(webhook).expect("removed fields must not block parsing");
    assert_eq!(
        parsed.spec.unknown_fields,
        ["config.auth", "config.defaultHeaders", "config.requestMethod"]
    );
}

/// A complex YAML key has no JSON representation. A failed diagnostic
/// projection must not invalidate an already typed resource.
#[test]
fn json_conversion_failure_is_skipped_and_leaves_object_untouched() {
    let mut parsed: EdgionPlugins = parse_resource_content(CLEAN_PLUGINS).expect("clean document must parse");
    let unconvertible_content = "? [a, b]\n: nested-key-seq\n";

    let projection = edgion_resources::yaml::document(unconvertible_content);
    assert!(projection.is_err());
    super::populate_unknown_fields_non_fatal(edgion_resources::ResourceKind::EdgionPlugins, projection, &mut parsed);

    assert!(
        parsed.spec.unknown_fields.is_empty(),
        "a YAML->JSON conversion failure must be skipped, not surfaced as spurious findings"
    );
}

/// An unsupported kind goes through `parse_resource_content` completely
/// unchanged — no findings machinery is invoked for it.
#[test]
fn unsupported_kind_is_unaffected() {
    let content = r#"
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: r1
  namespace: default
spec:
  hostnames: [example.com]
"#;
    let parsed: HTTPRoute = parse_resource_content(content).expect("HTTPRoute must still parse normally");
    assert_eq!(parsed.metadata.name.as_deref(), Some("r1"));
}

#[test]
fn offline_extension_with_complex_key_retains_resource_identity() {
    let source = format!("{CLEAN_PLUGINS}future:\n  ? [a, b]\n  : value\n");
    let metadata = edgion_resources::resource::meta::extract_resource_metadata(&source).unwrap();
    let resource = super::parse_resource_content_offline::<EdgionPlugins>(&source).unwrap();
    assert_eq!(metadata.name, resource.metadata.name);
    assert!(resource.spec.unknown_fields.is_empty());
}

#[test]
fn offline_parser_diagnostic_does_not_disclose_authored_values() {
    let source = CLEAN_PLUGINS.replace("requestPlugins:", "requestPlugins: private-sentinel\n  ignored:");
    let error = super::parse_resource_content_offline::<EdgionPlugins>(&source).unwrap_err();
    assert!(error.to_string().contains("invalid YAML"));
    assert!(!error.to_string().contains("private-sentinel"));
}

#[test]
fn advisory_kinds_preserve_raw_failure_precedence_and_text_type_errors() {
    let duplicate = CLEAN_PLUGINS.replace("name: clean-plugins", "name: first\n  name: second");
    let expected = edgion_resources::yaml::document(&duplicate).unwrap_err();
    let actual = parse_resource_content::<EdgionPlugins>(&duplicate).unwrap_err();
    assert_eq!(actual.to_string(), expected.to_string());

    let invalid = CLEAN_PLUGINS.replace("requestPlugins:", "requestPlugins: invalid\n  ignored:");
    assert!(edgion_resources::yaml::from_str::<serde_json::Value>(&invalid).is_ok());
    let expected = edgion_resources::yaml::from_str::<EdgionPlugins>(&invalid).unwrap_err();
    let actual = parse_resource_content::<EdgionPlugins>(&invalid).unwrap_err();
    assert_eq!(actual.to_string(), expected.to_string());
    assert_eq!(
        actual.location().map(|p| (p.line(), p.column())),
        expected.location().map(|p| (p.line(), p.column()))
    );
}

#[test]
fn offline_config_map_preserves_distinct_string_keys() {
    use k8s_openapi::api::core::v1::ConfigMap;
    let source = "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: sample}\ndata: {0x10: hex, 16: decimal}";
    let config = super::parse_resource_content_offline::<ConfigMap>(source).unwrap();
    let data = config.data.unwrap();
    assert_eq!(data["0x10"], "hex");
    assert_eq!(data["16"], "decimal");
    assert!(super::parse_resource_content_offline::<ConfigMap>(&source.replace("0x10", "'16'")).is_err());
}
