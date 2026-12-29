use super::*;

fn spec(yaml: &str) -> SuccessSpec {
    crate::yaml::from_str(yaml).unwrap()
}

/// Test-only convenience wrapper: `classify_detail(..) == Success` as a bool.
/// `classify_success` (the former production wrapper of the same shape) was
/// removed as dead code — it had no caller outside its own tests, and every
/// real call site (the outbound retry loop) needs the finer-grained
/// `SuccessOutcome` from `classify_detail` anyway.
fn is_success(spec: Option<&SuccessSpec>, status: u16, body: &[u8], is_json: bool) -> bool {
    classify_detail(spec, status, body, is_json) == SuccessOutcome::Success
}

#[test]
fn status_only_defaults_to_2xx_when_absent() {
    assert!(is_success(None, 200, b"", false));
    assert!(!is_success(None, 500, b"", false));
}

#[test]
fn body_equals_number_is_strict() {
    let s = spec("statusCodes: [200]\nbody:\n  - pointer: /code\n    equals: 0\n");
    assert!(is_success(Some(&s), 200, br#"{"code": 0}"#, true));
    assert!(!is_success(Some(&s), 200, br#"{"code": "0"}"#, true)); // strict: 0 != "0"
    assert!(!is_success(Some(&s), 200, br#"{"code": -101}"#, true));
}

#[test]
fn body_in_and_exists() {
    let s = spec("body:\n  - pointer: /status\n    in: [ok, accepted]\n  - pointer: /id\n    exists: true\n");
    assert!(is_success(Some(&s), 200, br#"{"status":"ok","id":"x"}"#, true));
    assert!(!is_success(Some(&s), 200, br#"{"status":"err","id":"x"}"#, true));
    assert!(!is_success(Some(&s), 200, br#"{"status":"ok"}"#, true)); // id missing
}

#[test]
fn body_predicate_on_non_json_is_failure() {
    let s = spec("body:\n  - pointer: /code\n    equals: 0\n");
    assert!(!is_success(Some(&s), 200, b"not json", false));
    assert!(!is_success(Some(&s), 200, b"{bad", true)); // unparseable
}

#[test]
fn status_and_body_are_anded() {
    let s = spec("statusCodes: [200]\nbody:\n  - pointer: /ok\n    equals: true\n");
    assert!(!is_success(Some(&s), 500, br#"{"ok": true}"#, true)); // status fails
    assert!(!is_success(Some(&s), 200, br#"{"ok": false}"#, true)); // body fails
    assert!(is_success(Some(&s), 200, br#"{"ok": true}"#, true));
}

/// `classify_detail` must distinguish StatusFail from BodyFail — this is the
/// dimension the outbound retry loop needs so `retry_on_body_failure` cannot
/// silently widen to cover a status the operator never listed in `retry_on_status`.
#[test]
fn classify_detail_distinguishes_status_fail_from_body_fail() {
    let s = spec("statusCodes: [200]\nbody:\n  - pointer: /code\n    equals: 0\n");
    assert_eq!(
        classify_detail(Some(&s), 404, br#"{"code": 0}"#, true),
        SuccessOutcome::StatusFail
    );
    assert_eq!(
        classify_detail(Some(&s), 200, br#"{"code": -101}"#, true),
        SuccessOutcome::BodyFail
    );
    assert_eq!(
        classify_detail(Some(&s), 200, br#"{"code": 0}"#, true),
        SuccessOutcome::Success
    );
}

/// With no `SuccessSpec` at all, a non-2xx status is still a StatusFail (not
/// a BodyFail — there are no body predicates to fail).
#[test]
fn classify_detail_no_spec_non_2xx_is_status_fail() {
    assert_eq!(classify_detail(None, 500, b"", false), SuccessOutcome::StatusFail);
    assert_eq!(classify_detail(None, 200, b"", false), SuccessOutcome::Success);
}

/// A non-JSON body with body predicates configured is a BodyFail, not a
/// StatusFail — the status already passed.
#[test]
fn classify_detail_non_json_with_body_predicates_is_body_fail() {
    let s = spec("body:\n  - pointer: /code\n    equals: 0\n");
    assert_eq!(
        classify_detail(Some(&s), 200, b"not json", false),
        SuccessOutcome::BodyFail
    );
}

// ── IMPORTANT 5: BodyPredicate arity enforcement ─────────────────────────

/// Zero operators (just a bare `pointer`) must be rejected at deserialize time.
#[test]
fn body_predicate_zero_operators_rejected() {
    let err = crate::yaml::from_str::<BodyPredicate>("pointer: /code\n")
        .expect_err("a predicate with no operator must fail to parse");
    assert!(err.to_string().contains("exactly one"), "got: {err}");
}

/// CRITICAL / IMPORTANT 5 regression: `{pointer: /code, exists: true, equals: 0}`
/// used to silently take `exists` (the first matching key in the externally
/// tagged enum) and drop `equals: 0` — letting a `200 {"code":-101}` classify
/// as success. Two operators on one entry must now be rejected outright.
#[test]
fn body_predicate_two_operators_rejected() {
    let err = crate::yaml::from_str::<BodyPredicate>("pointer: /code\nexists: true\nequals: 0\n")
        .expect_err("a predicate with two operators must fail to parse");
    assert!(err.to_string().contains("exactly one"), "got: {err}");
}

/// Exactly one operator parses fine and round-trips to the right variant.
#[test]
fn body_predicate_one_operator_accepted() {
    let p: BodyPredicate = crate::yaml::from_str("pointer: /code\nequals: 0\n").unwrap();
    assert_eq!(p.pointer, "/code");
    assert!(matches!(p.op, PredicateOp::Equals(v) if v == serde_json::json!(0)));

    let p: BodyPredicate = crate::yaml::from_str("pointer: /code\nnotEquals: 0\n").unwrap();
    assert!(matches!(p.op, PredicateOp::NotEquals(v) if v == serde_json::json!(0)));

    let p: BodyPredicate = crate::yaml::from_str("pointer: /code\nexists: false\n").unwrap();
    assert!(matches!(p.op, PredicateOp::Exists(false)));

    let p: BodyPredicate = crate::yaml::from_str("pointer: /code\nin: [1, 2]\n").unwrap();
    assert!(matches!(p.op, PredicateOp::In(v) if v.len() == 2));
}

// ── IMPORTANT 7: missing pointer semantics ────────────────────────────────

/// CRITICAL / IMPORTANT 7 regression: `notEquals` on a MISSING pointer used to
/// pass (`None != Some(v)` is vacuously true) — e.g. a `200 {"authenticated":
/// false}` response with no `/error` key would satisfy
/// `{pointer: /error, notEquals: true}` and be classified success. A missing
/// pointer must now be a failure for `notEquals`.
#[test]
fn missing_pointer_with_not_equals_is_failure() {
    let s = spec("body:\n  - pointer: /error\n    notEquals: true\n");
    assert_eq!(
        classify_detail(Some(&s), 200, br#"{"authenticated": false}"#, true),
        SuccessOutcome::BodyFail
    );
}

/// `exists: false` is the one operator that may legitimately succeed on a
/// missing pointer.
#[test]
fn missing_pointer_with_exists_false_is_success() {
    let s = spec("body:\n  - pointer: /error\n    exists: false\n");
    assert_eq!(
        classify_detail(Some(&s), 200, br#"{"authenticated": false}"#, true),
        SuccessOutcome::Success
    );
}

/// `equals` and `in` on a missing pointer were already correct (covered here
/// for completeness alongside the `notEquals` regression above).
#[test]
fn missing_pointer_with_equals_and_in_is_failure() {
    let s = spec("body:\n  - pointer: /code\n    equals: 0\n");
    assert_eq!(
        classify_detail(Some(&s), 200, br#"{"other": 1}"#, true),
        SuccessOutcome::BodyFail
    );
    let s = spec("body:\n  - pointer: /code\n    in: [1, 2]\n");
    assert_eq!(
        classify_detail(Some(&s), 200, br#"{"other": 1}"#, true),
        SuccessOutcome::BodyFail
    );
}

// ── MINOR: empty `statusCodes` rejected ──────────────────────────────────

/// An explicit `statusCodes: []` silently means "any 2xx" (same as omitting
/// the field) — a Helm template rendering an empty list would widen an auth
/// allow-list with no admission signal. Reject it.
#[test]
fn empty_status_codes_rejected() {
    let s = spec("statusCodes: []\n");
    let err = validate_success(&s).expect("empty statusCodes must be rejected");
    assert!(err.contains("statusCodes"), "got: {err}");
}

#[test]
fn omitted_status_codes_accepted() {
    let s = spec("body:\n  - pointer: /code\n    equals: 0\n");
    assert!(validate_success(&s).is_none());
}

#[test]
fn non_empty_status_codes_accepted() {
    let s = spec("statusCodes: [200, 201]\n");
    assert!(validate_success(&s).is_none());
}

#[test]
fn null_equality_operands_round_trip_and_classify_strictly() {
    for operator in ["equals", "notEquals"] {
        let wire = serde_json::json!({"pointer": "/error", operator: null});
        let yaml = format!("pointer: /error\n{operator}: null\n");
        let predicates = [
            serde_json::from_value::<BodyPredicate>(wire.clone()).unwrap(),
            crate::yaml::from_str::<BodyPredicate>(&yaml).unwrap(),
        ];
        for predicate in predicates {
            let json_round_trip: BodyPredicate =
                serde_json::from_str(&serde_json::to_string(&predicate).unwrap()).unwrap();
            let yaml_round_trip: BodyPredicate =
                crate::yaml::from_str(&serde_saphyr::to_string(&predicate).unwrap()).unwrap();
            assert_eq!(serde_json::to_value(json_round_trip).unwrap(), wire);
            assert_eq!(serde_json::to_value(yaml_round_trip).unwrap(), wire);
            let spec = SuccessSpec {
                body: vec![predicate],
                ..Default::default()
            };
            for (body, matches) in [
                (br#"{"error":null}"#.as_slice(), operator == "equals"),
                (br#"{"error":"denied"}"#.as_slice(), operator == "notEquals"),
                (br#"{}"#.as_slice(), false),
            ] {
                let expected = if matches {
                    SuccessOutcome::Success
                } else {
                    SuccessOutcome::BodyFail
                };
                assert_eq!(classify_detail(Some(&spec), 200, body, true), expected);
                assert_eq!(
                    classify_detail(Some(&spec), 500, body, true),
                    SuccessOutcome::StatusFail
                );
            }
        }
    }
}

#[test]
fn present_null_never_disappears_from_operator_arity() {
    for operator in ["equals", "notEquals"] {
        for (other, operand) in [
            ("equals", "null"),
            ("notEquals", "null"),
            ("exists", "true"),
            ("in", "[null]"),
        ] {
            if other == operator {
                continue;
            }
            for fields in [
                format!("\"{operator}\":null,\"{other}\":{operand}"),
                format!("\"{other}\":{operand},\"{operator}\":null"),
            ] {
                let wire = format!("{{\"pointer\":\"/error\",{fields}}}");
                assert!(serde_json::from_str::<BodyPredicate>(&wire).is_err(), "{wire}");
                assert!(crate::yaml::from_str::<BodyPredicate>(&wire).is_err(), "{wire}");
            }
        }
    }
    for operator in ["exists", "in"] {
        for extra in ["", ",\"equals\":0", ",\"equals\":null"] {
            let wire = format!("{{\"pointer\":\"/error\",\"{operator}\":null{extra}}}");
            assert!(serde_json::from_str::<BodyPredicate>(&wire).is_err(), "{wire}");
            assert!(crate::yaml::from_str::<BodyPredicate>(&wire).is_err(), "{wire}");
        }
    }
}

#[test]
fn null_predicates_retain_unknown_duplicate_and_missing_operator_rejection() {
    for wire in [
        r#"{"pointer":"/error"}"#,
        r#"{"pointer":"/error","equals":null,"unknown":true}"#,
        r#"{"pointer":"/error","equals":null,"equals":0}"#,
        r#"{"pointer":"/error","notEquals":null,"notEquals":null}"#,
        r#"{"pointer":"/error","exists":true,"exists":false}"#,
        r#"{"pointer":"/error","in":[null],"in":[1]}"#,
    ] {
        assert!(serde_json::from_str::<BodyPredicate>(wire).is_err(), "{wire}");
        assert!(crate::yaml::from_str::<BodyPredicate>(wire).is_err(), "{wire}");
    }
}
