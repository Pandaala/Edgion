use super::*;
use serde_json::json;

#[test]
fn upstream_priority_defaults_and_explicit_values_survive_transport() {
    assert_eq!(RegionRouteConfig::default().upstream_priority, 100);
    let from = json!({"type": "header", "name": "X-Target"});
    for (kind, config, default) in [
        (
            "Canary",
            json!({"enable": true, "activeProfile": "stable", "profiles": {"stable": {"name": "app"}}}),
            0,
        ),
        ("DirectEndpoint", json!({"from": from}), 0),
        ("DynamicInternalUpstream", json!({"from": from}), 0),
        (
            "DynamicExternalUpstream",
            json!({"from": from, "domainMap": {"east": {"domain": "east.example.com"}}}),
            0,
        ),
        ("RegionRoute", json!({"clusterRegionRef": {"name": "regions"}}), 100),
    ] {
        let mut wire = json!({"type": kind, "config": config});
        for priority in [None, Some(0), Some(u16::MAX)] {
            if let Some(value) = priority {
                wire["config"]["upstreamPriority"] = json!(value);
            }
            let plugin: EdgionPlugin = serde_json::from_value(wire.clone()).unwrap();
            let encoded = serde_json::to_value(plugin).unwrap();
            assert_eq!(
                encoded["config"]["upstreamPriority"],
                priority.unwrap_or(default),
                "{kind}"
            );
        }
        for invalid in [json!(-1), json!(65536), json!("1"), json!(null)] {
            wire["config"]["upstreamPriority"] = invalid;
            assert!(serde_json::from_value::<EdgionPlugin>(wire.clone()).is_err(), "{kind}");
        }
    }
}

#[test]
fn typed_ai_conversion_category_excludes_other_transport_plugins() {
    for (wire, expected) in [
        (json!({"type":"AiProxy","config":{"api":"openaiChat"}}), true),
        (json!({"type":"AiGuard","config":{}}), true),
        (
            json!({"type":"Guardrail","config":{"target":{"name":"guard","port":8080},"request":{"path":{"template":"/decision"}}}}),
            true,
        ),
        (
            json!({"type":"ExtProc","config":{"grpcService":{"target":"processor.example:9000"}}}),
            false,
        ),
        (json!({"type":"BandwidthLimit","config":{"rate":"100kb"}}), false),
        (
            json!({"type":"Wasm","config":{"artifactRefs":[{"name":"missing"}]}}),
            false,
        ),
        (
            json!({"type":"GrpcJsonTranscoder","config":{"descriptor":{"type":"configMapRef","name":"schema","key":"test.pb"},"services":["test.TestService"]}}),
            false,
        ),
        (json!({"type":"RequestHeaderModifier","config":{}}), false),
    ] {
        let plugin: EdgionPlugin = serde_json::from_value(wire).unwrap();
        assert_eq!(plugin.is_ai_conversion_owner(), expected, "{}", plugin.type_name());
    }
    assert!(!EdgionPlugin::Unsupported.is_ai_conversion_owner());
}
