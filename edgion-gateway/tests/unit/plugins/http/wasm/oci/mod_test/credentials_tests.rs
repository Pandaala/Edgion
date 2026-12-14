use super::*;

#[test]
fn explicit_pull_secret_requires_matching_nonempty_registry_credentials() {
    let mut spec = WasmOciSpec {
        image: format!("private.test/auth@sha256:{}", "a".repeat(64)),
        ..Default::default()
    };
    assert!(validate_credentials(&spec).is_ok());
    spec.pull_secret_ref = Some(serde_json::from_value(serde_json::json!({"name":"creds"})).unwrap());
    assert!(validate_credentials(&spec).is_err());
    for invalid in [
        r#"{}"#,
        r#"{"auths":{"other.test":{"auth":"dTpw"}}}"#,
        r#"{"auths":{"private.test":{"auth":"Og=="}}}"#,
        r#"{"auths":{"private.test":{"auth":"private-marker"}}}"#,
    ] {
        spec.resolved_pull_secret = Some(invalid.into());
        let error = validate_credentials(&spec).unwrap_err();
        assert!(!error.contains("private-marker"));
    }
    spec.resolved_pull_secret = Some(r#"{"auths":{"private.test":{"auth":"dTpw"}}}"#.into());
    assert!(validate_credentials(&spec).is_ok());
    spec.pull_secret_ref = None;
    assert!(validate_credentials(&spec).is_err());
}
