use super::*;

fn valid_yaml() -> &'static str {
    r#"
provider:
  type: oauth2ClientCredentials
  tokenEndpoint: https://auth.example.com/oauth2/token
  clientAuthentication:
    activeSecretRef:
      name: oauth-client
  scopes: [inference.invoke]
"#
}

#[test]
fn minimal_config_parses_with_secure_defaults() {
    let config: CredentialSourceConfig = crate::yaml::from_str(valid_yaml()).expect("valid config must parse");
    assert_eq!(config.rotation, CredentialRotationConfig::default());
    assert!(config.egress.block_private);
    let CredentialSourceProvider::OAuth2ClientCredentials(provider) = &config.provider;
    assert_eq!(provider.parsed_default_token_lifetime().unwrap(), None);
    assert!(serde_json::to_value(provider)
        .unwrap()
        .get("defaultTokenLifetime")
        .is_none());
    assert_eq!(
        provider.client_authentication.method,
        OAuth2ClientAuthenticationMethod::ClientSecretBasic
    );
    assert!(config.validation_errors().is_empty());
}

#[test]
fn oauth2_default_lifetime_is_optional_bounded_and_uses_whole_seconds() {
    for (raw, seconds) in [("40s", 40), ("1h30m", 5400), ("168h", 604800)] {
        let yaml = format!("{}  defaultTokenLifetime: {raw}\n", valid_yaml());
        let config: CredentialSourceConfig = crate::yaml::from_str(&yaml).unwrap();
        assert!(config.validation_errors().is_empty());
        let CredentialSourceProvider::OAuth2ClientCredentials(provider) = &config.provider;
        assert_eq!(
            provider.parsed_default_token_lifetime().unwrap(),
            Some(Duration::from_secs(seconds))
        );
        assert_eq!(serde_json::to_value(provider).unwrap()["defaultTokenLifetime"], raw);
    }
    for raw in ["", "3600", "0s", "39s", "40s1ms", "168h1s", "7d"] {
        let yaml = format!("{}  defaultTokenLifetime: '{raw}'\n", valid_yaml());
        let config: CredentialSourceConfig = crate::yaml::from_str(&yaml).unwrap();
        assert!(
            config
                .validation_errors()
                .iter()
                .any(|error| error.contains("provider.defaultTokenLifetime")),
            "{raw}"
        );
    }
}

#[test]
fn rejects_unsafe_endpoint_invalid_scopes_refs_and_rotation() {
    let yaml = r#"
provider:
  type: oauth2ClientCredentials
  tokenEndpoint: http://user:pass@auth.example.com/token?tenant=x#fragment
  clientAuthentication:
    activeSecretRef: {group: edgion.io, kind: LinkSys, name: source}
    previousSecretRef: {group: edgion.io, kind: LinkSys, name: source}
  scopes: [valid, "bad scope", valid]
rotation:
  interval: 1s
  requestTimeout: 61s
  retryInitialBackoff: 1m
  retryMaxBackoff: 1s
"#;
    let config: CredentialSourceConfig = crate::yaml::from_str(yaml).expect("structurally valid config must parse");
    let errors = config.validation_errors().join("; ");
    for expected in [
        "must use https",
        "group",
        "duplicates",
        "rotation.interval",
        "must not exceed",
    ] {
        assert!(errors.contains(expected), "missing {expected:?} in {errors}");
    }
}

#[test]
fn provider_and_system_discriminators_round_trip_exactly() {
    let config: CredentialSourceConfig = crate::yaml::from_str(valid_yaml()).expect("valid config must parse");
    let system = super::super::SystemConfig::CredentialSource(config);
    let value = serde_json::to_value(system).expect("system config must serialize");
    assert_eq!(value["type"], "credentialSource");
    assert_eq!(value["config"]["provider"]["type"], "oauth2ClientCredentials");
}

#[test]
fn rejects_unknown_fields() {
    let yaml = format!("{}unknownField: ignored\n", valid_yaml());
    assert!(crate::yaml::from_str::<CredentialSourceConfig>(&yaml).is_err());
}

#[test]
fn omitted_publication_defaults_to_persist_on() {
    let config: CredentialSourceConfig = crate::yaml::from_str(valid_yaml()).unwrap();
    assert!(config.publication.persist);
    assert!(config.validation_errors().is_empty());
}

#[test]
fn persist_false_is_accepted() {
    let ok: CredentialSourceConfig =
        crate::yaml::from_str(&(valid_yaml().to_string() + "publication:\n  persist: false\n")).unwrap();
    assert!(!ok.publication.persist);
    assert!(ok.validation_errors().is_empty());
}

#[test]
fn removed_memory_cap_is_rejected_in_both_publication_modes() {
    for persist in [false, true] {
        let yaml = format!(
            "{}publication:\n  persist: {persist}\n  memoryMaxKeys: 1\n",
            valid_yaml()
        );
        let error = crate::yaml::from_str::<CredentialSourceConfig>(&yaml).unwrap_err();
        assert!(error.to_string().contains("unknown field `memoryMaxKeys`"));
    }

    let publication = super::CredentialPublicationConfig::default();
    assert_eq!(
        serde_json::to_value(publication).unwrap(),
        serde_json::json!({ "persist": true })
    );
    let schema = serde_json::to_value(schemars::schema_for!(super::CredentialPublicationConfig)).unwrap();
    assert!(schema["properties"].get("persist").is_some());
    assert!(schema["properties"].get("memoryMaxKeys").is_none());
}

#[test]
fn publication_map_is_not_a_config_field() {
    let config: CredentialSourceConfig = crate::yaml::from_str(valid_yaml()).unwrap();
    let json = serde_json::to_value(&config).unwrap();
    assert!(json.get("generated").is_none());
    assert!(json.get("entries").is_none());
    assert!(json.get("memoryKeys").is_none());
}
