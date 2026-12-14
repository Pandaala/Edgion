use super::*;

#[test]
fn parses_bearer_challenge() {
    let c = parse_bearer_challenge(
        r#"Bearer realm="https://auth.example.com/token",service="registry.example.com",scope="repository:a/b:pull""#,
    )
    .unwrap();
    assert_eq!(c.realm, "https://auth.example.com/token");
    assert_eq!(c.service.as_deref(), Some("registry.example.com"));
    assert_eq!(c.scope.as_deref(), Some("repository:a/b:pull"));
    assert!(parse_bearer_challenge("Basic realm=\"x\"").is_none());
    assert!(parse_bearer_challenge("Bearer service=\"no-realm\"").is_none());
}

#[test]
fn bearer_parser_handles_case_tokens_quoted_commas_and_pairs() {
    let challenge = parse_bearer_challenge(
            "  bEaReR\tReAlM = \"https://auth.example/token?a=one,two\\\"three\\\\four\", SERVICE=registry.example, Scope=\"repository:a/b:pull\", extension=\"x,y\"  ",
        )
        .unwrap();
    assert_eq!(challenge.realm, "https://auth.example/token?a=one,two\"three\\four");
    assert_eq!(challenge.service.as_deref(), Some("registry.example"));
    assert_eq!(challenge.scope.as_deref(), Some("repository:a/b:pull"));
}

#[test]
fn bearer_parser_rejects_malformed_ambiguous_and_oversized_inputs() {
    for header in [
        r#"Bearer realm="unterminated"#,
        r#"Bearer realm="dangling\""#,
        r#"Bearer realm="https://auth", realm="https://other""#,
        r#"Bearer realm="https://auth", SERVICE=one, service=two"#,
        r#"Bearer realm="https://auth" trailing=value"#,
        r#"Bearer realm="https://auth","#,
        r#"Bearer realm="https://auth", bad"#,
    ] {
        assert!(
            parse_bearer_challenge(header).is_none(),
            "accepted malformed header: {header}"
        );
    }

    let too_many = format!(
        "Bearer realm=\"https://auth.example\",{}",
        (0..MAX_BEARER_CHALLENGE_PARAMS)
            .map(|index| format!("x{index}=value"))
            .collect::<Vec<_>>()
            .join(",")
    );
    assert!(parse_bearer_challenge(&too_many).is_none());
    assert!(parse_bearer_challenge(&format!("Bearer realm=\"{}\"", "x".repeat(MAX_BEARER_CHALLENGE_BYTES))).is_none());
}
