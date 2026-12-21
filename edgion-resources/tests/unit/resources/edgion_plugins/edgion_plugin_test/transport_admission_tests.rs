use super::*;
use serde_json::json;

#[test]
fn region_route_max_hops_survives_transport_and_rejects_invalid_types() {
    assert_eq!(RegionRouteConfig::default().max_hops, 1);
    let mut wire = json!({"type": "RegionRoute", "config": {"clusterRegionRef": {"name": "regions"}}});
    for limit in [None, Some(1), Some(0), Some(3), Some(u8::MAX)] {
        if let Some(value) = limit {
            wire["config"]["maxHops"] = json!(value);
        }
        let plugin: EdgionPlugin = serde_json::from_value(wire.clone()).unwrap();
        let encoded = serde_json::to_value(plugin).unwrap();
        let config = &encoded["config"];
        if limit.unwrap_or(1) == 1 {
            assert!(config.get("maxHops").is_none());
        } else {
            assert_eq!(config["maxHops"], limit.unwrap());
        }
        let EdgionPlugin::RegionRoute(decoded) = serde_json::from_value(encoded).unwrap() else {
            panic!("expected RegionRoute after transport");
        };
        assert_eq!(decoded.max_hops, limit.unwrap_or(1));
    }
    for invalid in [json!(-1), json!(256), json!(1.5), json!("0"), json!(null), json!(false)] {
        wire["config"]["maxHops"] = invalid;
        assert!(serde_json::from_value::<EdgionPlugin>(wire.clone()).is_err());
    }
}

#[test]
fn region_hop_header_is_reserved_for_request_outputs() {
    for (name, reserved) in [("X-Edgion-REGION-hop", true), ("X-Edgion-Region-Hop-Id", false)] {
        for (kind, config) in [
            ("KeyAuth", json!({"anonymous":"guest","upstreamHeaderFields":[name]})),
            ("HmacAuth", json!({"anonymous":"guest","upstreamHeaderFields":[name]})),
            (
                "ForwardAuth",
                json!({"target":{"name":"auth","port":8080},"decision":{"upstreamHeaders":[name]}}),
            ),
            (
                "JwtAuth",
                json!({"anonymous":"guest","claimsToHeaders":{"tenant":name}}),
            ),
            (
                "OpenidConnect",
                json!({"discovery":"https://idp.example.com/.well-known/openid-configuration","clientId":"client",
                "bearerOnly":true,"claimsToHeaders":{"tenant":name}}),
            ),
            ("JweDecrypt", json!({"secretRef":{"name":"jwe"},"forwardHeader":name})),
            (
                "JweDecrypt",
                json!({"secretRef":{"name":"jwe"},"payloadToHeaders":{"tenant":name}}),
            ),
            (
                "RegionRoute",
                json!({"clusterRegionRef":{"name":"regions"},
                "hashCalc":{"writeBack":[{"type":"header","name":name}]}}),
            ),
        ] {
            let plugin: EdgionPlugin = serde_json::from_value(json!({"type":kind,"config":config})).unwrap();
            let error = plugin.validation_error();
            if reserved {
                assert!(
                    error
                        .as_deref()
                        .is_some_and(|e| e.contains("reserved RegionRoute hop header")),
                    "{kind}: {error:?}"
                );
            } else {
                assert_eq!(error, None, "{kind}");
            }
        }
    }
}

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
