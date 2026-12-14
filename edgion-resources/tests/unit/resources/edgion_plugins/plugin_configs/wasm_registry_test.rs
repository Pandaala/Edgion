use super::*;

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

#[test]
fn selects_by_exact_host_and_legacy_url_key() {
    let json = format!(
        r#"{{"auths":{{"registry.internal:5000":{{"auth":"{}"}},"https://index.docker.io/v1/":{{"auth":"{}"}}}}}}"#,
        b64("alice:s3cret"),
        b64("bob:hub")
    );
    let a = select_registry_auth(&json, "registry.internal:5000").unwrap();
    assert_eq!((a.username.as_str(), a.password.as_str()), ("alice", "s3cret"));
    // docker.io API host matches the legacy key.
    let b = select_registry_auth(&json, "registry-1.docker.io").unwrap();
    assert_eq!(b.username, "bob");
    // An unknown registry has no usable credentials.
    assert!(select_registry_auth(&json, "other.example.com").is_none());
}

#[test]
fn credential_selection_has_explicit_exact_and_docker_hub_precedence() {
    let cases = [
        r#"{"auths":{"https://r.io/v1/":{"username":"url","password":"url-pass"},"r.io":{"username":"exact","password":"exact-pass"}}}"#,
        r#"{"auths":{"r.io":{"username":"exact","password":"exact-pass"},"https://r.io/v1/":{"username":"url","password":"url-pass"}}}"#,
    ];
    for json in cases {
        let selected = select_registry_auth(json, "r.io").unwrap();
        assert_eq!(
            (selected.username.as_str(), selected.password.as_str()),
            ("exact", "exact-pass")
        );
    }

    let docker = r#"{"auths":{"index.docker.io":{"username":"index","password":"index-pass"},"docker.io":{"username":"docker","password":"docker-pass"},"registry-1.docker.io":{"username":"api","password":"api-pass"}}}"#;
    let selected = select_registry_auth(docker, "registry-1.docker.io").unwrap();
    assert_eq!(
        (selected.username.as_str(), selected.password.as_str()),
        ("api", "api-pass")
    );

    let aliases = r#"{"auths":{"index.docker.io":{"username":"index","password":"index-pass"},"docker.io":{"username":"docker","password":"docker-pass"}}}"#;
    let selected = select_registry_auth(aliases, "registry-1.docker.io").unwrap();
    assert_eq!(
        (selected.username.as_str(), selected.password.as_str()),
        ("docker", "docker-pass")
    );

    let decorated_cases = [
        r#"{"auths":{"https://r.io/a":{"username":"https","password":"https-pass"},"http://r.io/z":{"username":"http","password":"http-pass"}}}"#,
        r#"{"auths":{"http://r.io/z":{"username":"http","password":"http-pass"},"https://r.io/a":{"username":"https","password":"https-pass"}}}"#,
    ];
    for json in decorated_cases {
        let selected = select_registry_auth(json, "r.io").unwrap();
        assert_eq!(
            (selected.username.as_str(), selected.password.as_str()),
            ("http", "http-pass")
        );
    }
}

#[test]
fn malformed_higher_priority_credentials_fail_closed() {
    let json = r#"{"auths":{"r.io":{"auth":"not-base64!"},"https://r.io/v1/":{"username":"fallback","password":"fallback-pass"}}}"#;
    assert!(select_registry_auth(json, "r.io").is_none());
}

#[test]
fn username_password_fields_work_and_malformed_errors() {
    let json = r#"{"auths":{"r.io":{"username":"u","password":"p"}}}"#;
    let a = select_registry_auth(json, "r.io").unwrap();
    assert_eq!((a.username.as_str(), a.password.as_str()), ("u", "p"));

    let auth_wins = format!(
        r#"{{"auths":{{"r.io":{{"auth":"{}","username":"fallback","password":"fallback-pass"}}}}}}"#,
        b64("encoded:encoded-pass")
    );
    let selected = select_registry_auth(&auth_wins, "r.io").unwrap();
    assert_eq!(
        (selected.username.as_str(), selected.password.as_str()),
        ("encoded", "encoded-pass")
    );

    assert!(select_registry_auth("not-json", "r.io").is_none());
    let no_colon = format!(r#"{{"auths":{{"r.io":{{"auth":"{}"}}}}}}"#, b64("nocolon"));
    assert!(select_registry_auth(&no_colon, "r.io").is_none());
}

#[test]
fn debug_output_redacts_password() {
    let auth = RegistryAuth {
        username: "alice".to_string(),
        password: "s3cret".to_string(),
    };
    let dbg = format!("{auth:?}");
    assert!(!dbg.contains("s3cret"), "password must not appear in Debug: {dbg}");
    assert!(!dbg.contains("alice"));
}
