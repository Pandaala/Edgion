use super::*;
use crate::resources::edgion_plugins::PluginValidation;

fn assert_invalid_rewrite(value: serde_json::Value, field: &str) {
    let mut config: ProxyRewriteConfig = serde_json::from_value(value).unwrap();
    let error = config.validation_error().expect("invalid rewrite accepted");
    assert!(error.starts_with(field), "{error}");
    assert!(!error.contains("private"));
    assert!(!config.precompile());
}

#[test]
fn static_host_requires_a_bare_authority_and_valid_port() {
    for host in [
        "",
        "bad host",
        "private@backend",
        "host:",
        "host:0",
        "host:65536",
        "host\nprivate",
    ] {
        assert_invalid_rewrite(serde_json::json!({"host": host}), "host");
    }
}

#[test]
fn static_uri_requires_an_origin_form_path_without_a_fragment() {
    for uri in [
        "",
        "*",
        "?q=1",
        "relative",
        "https://private/path",
        "/bad path",
        "/path#private",
        "/bad $",
        "/bad path/$arg_",
        "/path#private/$arg_",
        "$arg_/relative",
        "$1/without-regex",
        "$uri/bad path",
        "/$arg_key#private",
        "/$id?x=bad value",
        "relative/$id",
    ] {
        assert_invalid_rewrite(serde_json::json!({"uri": uri}), "uri");
    }
}

#[test]
fn encoded_uri_variables_cannot_supply_a_leading_slash() {
    for uri in [
        "$arg_prefix-v1/users",
        "$id-v1/users",
        "$arg_a$id?x=1",
        "$arg_prefix",
        "$arg_a-v1$uri",
    ] {
        assert_invalid_rewrite(serde_json::json!({"uri": uri}), "uri");
    }
    assert_invalid_rewrite(
        serde_json::json!({
            "uri": "$1-v1/users",
            "regexUri": {"pattern": "^/(.*)$", "replacement": "/$1"}
        }),
        "uri",
    );
}

#[test]
fn uri_validation_preserves_variable_and_literal_dollar_boundaries() {
    for uri in [
        "/literal/$arg_",
        "/$1",
        "$uri/suffix",
        "$uri",
        "$arg_optional$uri",
        "$arg_a$id$uri?lang=en",
        "$arg_key/path",
        "$id/path",
        "/$arg_key?x=%23",
    ] {
        let mut config = ProxyRewriteConfig {
            uri: Some(uri.into()),
            ..Default::default()
        };
        assert_eq!(config.validation_error(), None, "{uri}");
        assert!(config.precompile());
    }
    let mut config: ProxyRewriteConfig = serde_json::from_value(serde_json::json!({
        "uri": "$1/path",
        "regexUri": {"pattern": "^/(.*)$", "replacement": "/$1"}
    }))
    .unwrap();
    assert_eq!(config.validation_error(), None);
    assert!(config.precompile());
}

#[test]
fn empty_uri_expansions_do_not_count_against_the_literal_path_limit() {
    let path = format!("/{}", "a".repeat(u16::MAX as usize - 2));
    let mut config = ProxyRewriteConfig {
        uri: Some(format!("{path}$arg_optional")),
        ..Default::default()
    };
    assert!(config.precompile());
    config.uri = Some(format!("$arg_optional{path}"));
    assert!(config.precompile());
    config.uri = Some(format!("$arg_first$arg_second{path}"));
    assert!(config.precompile());
    config.uri = Some(format!("$uri{}", &path[1..]));
    assert!(config.precompile());
    config.uri = Some(format!("$uri{path}"));
    assert!(!config.precompile());
    config.uri = Some(format!("{path}x$arg_optional"));
    assert!(!config.precompile());
}

#[test]
fn static_headers_validate_every_operation_without_echoing_input() {
    use serde_json::json;
    for action in ["add", "set"] {
        let valid = json!({"name": "X-First", "value": "$uri"});
        for name in ["", "X private", "X:private", &"a".repeat(257)] {
            assert_invalid_rewrite(
                json!({"headers": {action: [valid, {"name": name, "value": "ok"}]}}),
                &format!("headers.{action}[1].name"),
            );
        }
        for value in ["private\r\n", "private\0", "$uri\nprivate"] {
            assert_invalid_rewrite(
                json!({"headers": {action: [{"name": "Authorization", "value": value}]}}),
                &format!("headers.{action}[0].value"),
            );
        }
    }
    for name in ["", "X private", "X:private", &"a".repeat(257)] {
        assert_invalid_rewrite(json!({"headers": {"remove": ["X-First", name]}}), "headers.remove[1]");
    }
}

#[test]
fn static_fields_allow_queries_templates_and_ordered_header_actions() {
    for uri in ["/", "/cost/$?x=%23", "$uri/suffix", "/$id/$arg_key?copy=$uri"] {
        let mut config: ProxyRewriteConfig = serde_json::from_value(serde_json::json!({
            "host": "[::1]:65535",
            "uri": uri,
            "headers": {
                "add": [{"name": "a".repeat(256), "value": ""}, {"name": "X-Test", "value": "$1-$arg_key"}],
                "set": [{"name": "x-test", "value": "$uri"}, {"name": "Content-Length", "value": "0"}],
                "remove": ["X-Test"]
            }
        }))
        .unwrap();
        assert_eq!(config.validation_error(), None);
        assert!(config.precompile());
    }
}

/// Verify that `PluginValidation::validation_error()` works WITHOUT a prior `precompile()` call.
/// The trait impl calls `check_fields()` directly, so no mutable state is required.
#[test]
fn validation_error_returns_field_error_without_validate_call() {
    // Construct an invalid config (host conflict) without calling precompile().
    let config = ProxyRewriteConfig {
        host: Some("backend.svc".to_string()),
        headers: Some(HeaderActions {
            add: None,
            set: Some(vec![HeaderEntry {
                name: "Host".to_string(),
                value: "other.svc".to_string(),
            }]),
            remove: None,
        }),
        ..Default::default()
    };

    let result = PluginValidation::validation_error(&config);
    assert_eq!(
        result,
        Some(
            "Conflict: 'host' field and 'headers.set' with Host header both configured. Use only 'host' field."
                .to_string()
        )
    );
}

#[test]
fn validation_error_returns_none_for_valid_config() {
    let config = ProxyRewriteConfig {
        uri: Some("/new/path".to_string()),
        ..Default::default()
    };

    assert!(PluginValidation::validation_error(&config).is_none());
}

#[test]
fn validation_error_returns_error_for_invalid_regex_without_validate_call() {
    let config = ProxyRewriteConfig {
        regex_uri: Some(RegexUri {
            pattern: r"[invalid".to_string(),
            replacement: "/users/$1".to_string(),
        }),
        ..Default::default()
    };

    let result = PluginValidation::validation_error(&config);
    assert!(result.is_some());
    assert!(result.unwrap().contains("Invalid regex pattern"));
}
