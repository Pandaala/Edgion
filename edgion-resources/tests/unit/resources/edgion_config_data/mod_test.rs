use super::*;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

#[test]
fn removed_active_is_never_transported_or_used_for_selection() {
    use serde_json::json;
    for (kind, config) in [
        ("IpList", json!({"items": []})),
        ("Selector", json!({})),
        ("ProxyProtocolTrust", json!({"mode":"required"})),
        ("WasmArtifact", json!({"source":{"file":"demo.wasm"}})),
        (
            "WafPolicy",
            json!({"defaultProfile":"low","profiles":{"low":{"bundleRefs":[{"name":"base"}]}}}),
        ),
        (
            "WafRuleBundle",
            json!({"version":"1","profile":"local","provenance":"test/revision",
            "roots":["main.conf"],"rules":[{"name":"main.conf","content":"SecAction \"id:1,phase:1,pass\""}]}),
        ),
    ] {
        let mut raw = json!({"data":{"type":kind,"config":config}});
        let decode = |value| EdgionConfigData::new("example", serde_json::from_value(value).unwrap());
        let original = decode(raw.clone());
        assert!(original.validate_pre_parse().is_empty(), "{kind}");
        let schema = edgion_config_data_spec_schema();
        assert!(
            crate::schema_check::unknown_key_paths(&raw, schema).is_empty(),
            "{kind}"
        );
        raw["active"] = json!("low");
        assert_eq!(
            crate::schema_check::unknown_key_paths(&raw, schema),
            ["active"],
            "{kind}"
        );
        let submitted = decode(raw);
        if !matches!(kind, "IpList" | "Selector") {
            assert_eq!(
                submitted.validate_pre_parse(),
                ["Remove the unsupported field spec.active"],
                "{kind}"
            );
        }
        let wire = serde_json::to_value(&submitted.spec).unwrap();
        assert!(wire.get("active").is_none());
        let received = decode(wire);
        for resource in [submitted, received] {
            match kind {
                "IpList" | "Selector" => {
                    assert!(resource.spec.enable);
                    assert!(resource.validate_pre_parse().is_empty());
                    assert_eq!(
                        serde_json::to_value(&resource.spec).unwrap(),
                        serde_json::to_value(&original.spec).unwrap()
                    );
                }
                "ProxyProtocolTrust" => assert!(!resource.spec.enable),
                _ => assert!(!resource.validate_pre_parse().is_empty(), "{kind}"),
            }
        }
    }
}

#[test]
fn iplist_with_duplicate_cidr_is_partial_not_pre_parse_error() {
    use crate::matcher::ip_cidr_helpers::collect_entry_errors;
    let items = vec![
        IpGroup {
            name: "a".into(),
            description: None,
            cidrs: vec!["10.0.0.0/8".into()],
        },
        IpGroup {
            name: "b".into(),
            description: None,
            cidrs: vec!["10.0.0.0/8".into()],
        },
    ];
    let spec = EdgionConfigDataSpec {
        current_status: None,
        enable: true,
        visibility: ConfigDataVisibility::Namespace,
        data: ConfigEntry::IpList(IpListData { items: items.clone() }),
        unknown_fields: Vec::new(),
    };
    let ed = EdgionConfigData {
        metadata: ObjectMeta {
            name: Some("dup".into()),
            namespace: Some("default".into()),
            ..Default::default()
        },
        spec,
        status: None,
    };
    // Partial-good: no pre_parse error any more.
    assert!(ed.validate_pre_parse().is_empty());
    // The duplicate is surfaced by collect_entry_errors (drives PartiallyInvalid).
    let errs = collect_entry_errors(&items);
    assert_eq!(errs.len(), 1);
    assert!(errs[0].reason.contains("duplicate CIDR"));
}

#[test]
fn iplist_host_bit_duplicate_is_partial_not_pre_parse_error() {
    // 10.0.0.0/8 and 10.0.0.1/8 normalize to the same /8 prefix in the radix builder.
    let items = vec![
        IpGroup {
            name: "a".into(),
            description: None,
            cidrs: vec!["10.0.0.0/8".into()],
        },
        IpGroup {
            name: "b".into(),
            description: None,
            cidrs: vec!["10.0.0.1/8".into()],
        },
    ];
    let spec = EdgionConfigDataSpec {
        current_status: None,
        enable: true,
        visibility: ConfigDataVisibility::Namespace,
        data: ConfigEntry::IpList(IpListData { items: items.clone() }),
        unknown_fields: Vec::new(),
    };
    let ed = EdgionConfigData {
        metadata: ObjectMeta {
            name: Some("host-bit-dup".into()),
            namespace: Some("default".into()),
            ..Default::default()
        },
        spec,
        status: None,
    };
    assert!(ed.validate_pre_parse().is_empty());
    // Note: collect_entry_errors compares normalized CIDR strings; 10.0.0.1/8 vs 10.0.0.0/8
    // normalize differently as strings, so this case is caught at radix build() / index time,
    // not here. Assert at least that pre_parse no longer rejects it.
}
