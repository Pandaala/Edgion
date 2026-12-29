---
name: chrono-display-panic
description: Use when reviewing DSL time_format errors, UTC output and fallible formatting on the data plane.
knowledge_type: regression-guards
---

# Fallible UTC formatting in DSL builtins

## Conclusion and scope

`BuiltinId::TimeFormat` in `edgion-gateway/src/plugins/http/dsl/lang/builtins.rs`
writes through `edgion_resources::utc_format::write_utc` into the result buffer.
Invalid directives must return `RuntimeError::ApiError` without unwinding.
Discard partial output on error. Never call `.to_string()` on a user-controlled
formatter whose `Display::fmt` can return an error.

Check the 256-byte format limit before timestamp validation. Nil and timestamps
outside the Jiff `Timestamp::from_second` range return nil without parsing the
pattern. A successful result is checked in UTF-8 bytes. An invalid format wins
over an oversized partial prefix. See the [builtin error contract](../../../03-coding/dsl/builtin-error-semantics.md).

## Rationale and evidence

The original May 2026 correction replaced a panic-prone Chrono
`DelayedFormat::to_string` call with fallible formatting. The subsequent use of
`DelayedFormat::write_to` avoided copying an intermediate formatted String.
The `migrate-chrono-to-jiff` task retains the direct writer and error contract.
Jiff's strftime dialect differs from the public script language. In particular,
`%Q` is a Jiff time zone identifier but an invalid Edgion directive, while
`%%Q` is literal text. The shared writer constrains directives and padding,
preserves the UTC spelling and grouped fractional precision, and maps Jiff
formatting failures to `fmt::Error`. The builtin maps that error to `ApiError`.

The same writer handles [Elasticsearch index dates](../../link-sys/regression-guards/elasticsearch-date-pattern-admission.md).
Failure policies remain local to each consumer.

## Alternatives and limits

Both `DslPlugin::run_request` and `run_upstream_response` invoke `execute_safe`
in `lang/vm.rs`. The VM catches unwinding panics, discards the payload and
records only `vm panic` in `PluginLog`. A typed formatting failure reaches the
`api error` classification without logging the script's supplied format.
`apply_error_policy` applies `Ignore`, `Deny` or `DenyWith`. Relying on the
panic boundary would lose the typed failure and cannot catch process aborts.

## Verification and re-evaluation

- `edgion-resources/tests/unit/utc_format_test.rs` covers directive validation,
  UTC fields, padding, fractional groups and pre-epoch seconds.
- `edgion-gateway/tests/unit/plugins/http/dsl/mod_test/p3_utility_tests.rs`
  covers `test_time_format_invalid_specifier_returns_api_error`, the length
  limits, error priority, empty formats and out-of-range timestamps.
- The DSL integration suite exercises `%Q` with both deny and ignore policies.
  A builtin unit test alone cannot establish those request-level outcomes.
- Recheck this boundary on formatter, timestamp range, VM entry-point or
  error-policy changes. Related source IDs are `migrate-chrono-to-jiff` and
  `ARCH-025` for the Elasticsearch consumer.
