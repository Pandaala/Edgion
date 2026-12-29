use super::*;
use crate::resources::edgion_stream_plugins::{EdgionStreamPlugin, StreamPluginEntry};

#[test]
fn accepts_bounds_and_rejects_out_of_range_values() {
    for value in [0, 1, 2, MAX_CONNECTION_LIMIT, MAX_CONNECTION_LIMIT + 1] {
        let aggregate = Some(value);
        let source = Some(PerSourceIpConnectionLimit { max_connections: value });
        for (field, max_connections, per_source_ip) in [
            ("maxConnections", aggregate, None),
            ("perSourceIp.maxConnections", None, source.clone()),
            ("perSourceIp.maxConnections", Some(10), source),
            (
                "maxConnections",
                aggregate,
                Some(PerSourceIpConnectionLimit { max_connections: 2 }),
            ),
        ] {
            let config = ConnectionLimitConfig {
                max_connections,
                per_source_ip,
            };
            if value == 0 || value > MAX_CONNECTION_LIMIT {
                assert!(config
                    .validation_error()
                    .unwrap()
                    .starts_with(&format!("'{field}' must be between 1 and 10000000")));
            } else {
                assert_eq!(config.validation_error(), None);
            }
        }
    }
}

#[test]
fn deserializes_as_stage_one_variant_with_camel_case_config() {
    let plugin: EdgionStreamPlugin =
        crate::yaml::from_str("type: ConnectionLimit\nconfig:\n  maxConnections: 25\n").unwrap();
    let EdgionStreamPlugin::ConnectionLimit(config) = &plugin else {
        panic!("expected ConnectionLimit, got {}", plugin.type_name());
    };
    assert_eq!(config.max_connections, Some(25));
    assert!(config.per_source_ip.is_none());
    assert_eq!(plugin.type_name(), "ConnectionLimit");
}

#[test]
fn missing_both_limits_fails_shared_validation() {
    let config: ConnectionLimitConfig = crate::yaml::from_str("{}").unwrap();
    let error = config.validation_error().unwrap();
    assert!(error.contains("maxConnections") && error.contains("perSourceIp"));
}

#[test]
fn source_only_and_combined_entries_preserve_their_wire_shape() {
    for config in [
        serde_json::json!({"perSourceIp": {"maxConnections": 2}}),
        serde_json::json!({"maxConnections": 25, "perSourceIp": {"maxConnections": 2}}),
    ] {
        let wire = serde_json::json!({"type": "ConnectionLimit", "config": config});
        let entry: StreamPluginEntry = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&entry).unwrap(), wire);
        let EdgionStreamPlugin::ConnectionLimit(limit) = entry.plugin else {
            panic!("expected ConnectionLimit");
        };
        assert_eq!(limit.validation_error(), None);
        assert_eq!(limit.per_source_ip.unwrap().max_connections, 2);
    }
}

#[test]
fn invalid_or_unsupported_source_settings_cannot_fall_back_to_aggregate_only() {
    use serde_json::json;
    for extra in [
        json!({}),
        json!({"maxConnections":2, "ipSource":"RemoteIp"}),
        json!({"maxConnections":2, "mode":"Redis"}),
        json!({"maxConnections":"invalid"}),
        json!(false),
        json!([2]),
        json!(null),
    ] {
        let esp: crate::EdgionStreamPlugins = serde_json::from_value(json!({
            "metadata":{"name":"limit","namespace":"default"},
            "spec":{"plugins":[{"type":"ConnectionLimit","config":{"maxConnections":100,"perSourceIp":extra}}]}
        }))
        .unwrap();
        let wire = serde_json::to_value(esp).unwrap();
        assert_eq!(
            wire["spec"]["plugins"][0]["config"]["perSourceIp"],
            json!({"maxConnections":0})
        );
        let synced: crate::EdgionStreamPlugins = serde_json::from_value(wire).unwrap();
        let EdgionStreamPlugin::ConnectionLimit(limit) = &synced.spec.plugins.unwrap()[0].plugin else {
            panic!("expected ConnectionLimit");
        };
        assert!(limit.validation_error().unwrap().contains("perSourceIp.maxConnections"));
    }
}
