use super::*;
use crate::resources::edgion_gateway_config::EdgionGatewayConfigSpec;

#[test]
fn default_values() {
    let cfg = PathNormalizationConfig::default();
    assert!(cfg.merge_slashes && cfg.remove_dot_segments);
    assert!(!cfg.remove_trailing_slash);
    assert_eq!(cfg.encoded_slash, EncodedSlash::Preserve);
    assert_eq!(cfg.encoded_backslash, EncodedBackslash::Literal);
    assert_eq!(cfg.backslash, Backslash::Literal);
    assert_eq!(cfg.match_path, MatchPath::Normalized);
    assert!(!cfg.reject_invalid_percent_encoding);
    for yaml in ["{}", "pathNormalization: {}"] {
        let spec: EdgionGatewayConfigSpec = crate::yaml::from_str(yaml).unwrap();
        assert_eq!(spec.path_normalization, cfg);
    }
}

#[test]
fn deserialize_from_yaml() {
    let spec: EdgionGatewayConfigSpec = crate::yaml::from_str(
        "pathNormalization:\n  removeTrailingSlash: true\n  matchPath: FullyDecoded\n  pathParameters: Servlet\n  encodedSlash: Reject\n  encodedBackslash: Redirect\n  rejectInvalidPercentEncoding: true"
    ).unwrap();
    let cfg = spec.path_normalization;
    assert_eq!(cfg.encoded_slash, EncodedSlash::Reject);
    assert!(cfg.remove_trailing_slash);
    assert_eq!(cfg.match_path, MatchPath::FullyDecoded);
    assert_eq!(cfg.path_parameters, PathParameters::Servlet);
    assert_eq!(cfg.encoded_backslash, EncodedBackslash::Redirect);
    assert!(cfg.reject_invalid_percent_encoding);
    let value = serde_json::to_value(spec).unwrap();
    assert_eq!(value["pathNormalization"]["encodedSlash"], "Reject");
    assert_eq!(
        serde_json::from_value::<EdgionGatewayConfigSpec>(value)
            .unwrap()
            .path_normalization,
        cfg
    );
}

#[test]
fn deserialize_partial() {
    let cfg: PathNormalizationConfig = crate::yaml::from_str("mergeSlashes: false").unwrap();
    assert_eq!(
        cfg,
        PathNormalizationConfig {
            merge_slashes: false,
            ..Default::default()
        }
    );
}

#[test]
fn reject_invalid_fields_and_enum_values() {
    for invalid in [
        "unknown: true",
        "encodedSlash: Literal",
        "backslash: redirect",
        "matchPath: Invalid",
        "mergeSlashes: null",
        "removeTrailingSlash: null",
        "pathParameters: ServletLike",
    ] {
        assert!(
            crate::yaml::from_str::<PathNormalizationConfig>(invalid).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn strip_only_special_parameters_by_default() {
    assert_eq!(
        PathNormalizationConfig::default().path_parameters,
        PathParameters::StripDotAndEmpty
    );
}

#[test]
fn deserialize_preserve_path_parameters() {
    let cfg: PathNormalizationConfig = crate::yaml::from_str("pathParameters: Preserve").unwrap();
    assert_eq!(cfg.path_parameters, PathParameters::Preserve);
}

#[test]
fn forward_normalized_path_default_true() {
    assert_eq!(PathNormalizationConfig::default().forward_path, ForwardPath::Normalized);
}

#[test]
fn deserialize_forward_raw_path() {
    let cfg: PathNormalizationConfig = crate::yaml::from_str("forwardPath: Raw").unwrap();
    assert_eq!(cfg.forward_path, ForwardPath::Raw);
}

#[test]
fn encoded_character_set_round_trips_as_names_and_does_not_affect_literal_binding() {
    let cfg: PathNormalizationConfig =
        crate::yaml::from_str(r#"rejectEncodedCharacters: [Hash, "Null", QuestionMark, Percent, Semicolon]"#).unwrap();
    assert_eq!(cfg.literal_policy(), PathNormalizationConfig::default());
    let json = serde_json::to_value(cfg).unwrap();
    assert_eq!(
        json["rejectEncodedCharacters"],
        serde_json::json!(["Null", "Semicolon", "Percent", "QuestionMark", "Hash"])
    );
    assert_eq!(serde_json::from_value::<PathNormalizationConfig>(json).unwrap(), cfg);
    for bad in ["[Hash, Hash]", "[Slash]", "[Unknown]", "null", "true"] {
        assert!(crate::yaml::from_str::<PathNormalizationConfig>(&format!("rejectEncodedCharacters: {bad}")).is_err());
    }
}
