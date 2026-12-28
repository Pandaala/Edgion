---
name: raw-stream-message-eligibility
description: Review SecLang msg eligibility for raw request-body streaming and prefix inspection.
knowledge_type: intentional-design
---

# Message actions in raw streaming and prefix inspection

## Conclusion and scope

Keep `msg` off the raw streaming action list. An otherwise streamable phase-2
`REQUEST_BODY @pm` rule with even a literal message requires `BoundedSnapshot`.
The independent prefix check accepts a literal message on an eligible rule.
In `seclang/compiler/generation.rs`, `check_request_body_prefix` rejects macros
across the generation before `prefix_actions_supported` admits `Msg`.

## Rationale and evidence

`Transaction::start_request_body_stream` refuses generations with snapshot
units. For eligible rules, `execute_request_body_stream_chunk` records boolean
results. In `seclang/transaction/units.rs`, `boolean_member_matches_into` uses
`MemberMatch::default()`, leaving the matched value and name absent.

On a hit, `admit_unit_commit` calls `validate_runtime_actions`. Even when
`expand_template::<false>` discards the output, it checks the expanded length.
Admitting every `Msg` would let `%{MATCHED_VAR}` or `%{MATCHED_VAR_NAME}`
contribute zero bytes in place of a real value or name, potentially missing a
length error. The compiler's `has_body_macro` flag tracks `ARGS` references
and cannot exclude these match-dependent macros.

## Alternatives and limits

`is_streaming_safe_action` receives only the action kind. Accepting literal
messages separately would require inspecting the operand or recording its
dependencies. We accept the narrower streaming eligibility to keep this check
simple. The [Gateway uses prefix or full inspection](../../http-body/regression-guards/waf-prefix-before-dispatch.md#dormant-streaming-projection-decision),
so relaxing this restriction offers no current Gateway traffic benefit.

## Verification and re-evaluation

`cargo test -p edgion-waf --lib -- compiler::tests transaction::tests` passed
226 tests. `streaming_raw_member_rejects_msg_action` and
`prefix_member_accepts_msg_action` cover literal eligibility.
`discarded_action_templates_preserve_bytes_and_length_errors` checks expansion
limits separately. These tests do not exercise a stream with templated messages.
Revisit if a production consumer needs raw streaming, match state changes,
or the prefix macro gate or template validation changes.

## Resolution references

- `waf-streaming-raw-member-msg-action` — investigation opened 2026-11-07.
  The user accepted retaining the restriction and documenting the tradeoff.
