---
name: header-mutation-permissions
description: Review ExtProc mutationRules, action decoding, request Host protection and phase atomicity.
knowledge_type: regression-guards
---

# ExtProc header mutation permissions

## Conclusion and scope

`ExtProcConfig.mutation_rules` restricts writes and removals. It does not
filter the headers disclosed to a processor. An omitted allow list permits
otherwise editable names, an empty list permits none, and deny wins over
allow. Exact names and trailing-star prefixes match without ASCII case
distinctions. Reject null allow lists and invalid patterns at configuration
load. Each list admits up to 64 entries of at most 256 bytes each.
Require a map for the rules block. Serde's derived struct decoder would
otherwise accept positional arrays and silently interpret `[]` as all
defaults, granting unrestricted access to editable fields.
Require a string for `onViolation`. Serde otherwise also accepts a unit
variant encoded as a single-key object. The normal dispatcher checks the
configuration before construction. Direct callers of `ExtProc::create_attached`
also need the shared `validation_error()` gate in `build_with_identity`:
a bound reference alone would let a bare star become an empty prefix.

## Rationale and evidence

In `edgion-gateway/src/plugins/http/ext_proc/`, ordinary and local-reply
writers previously coerced unknown action numbers to append. Checking a new
Error policy only while writing would let earlier siblings take effect before
a late rejection. In `mutation.rs`, `prepare`
checks the [original operation count](header-mutation-operation-cap.md) and
every action before filtering the owned lists. In `plugin.rs`, header verdict
validation precedes mode overrides, buffered body replacement and writes.
`immediate_action` applies the same checks to enabled replies including the
streamed request handler. Disabled replies remain suppressed without validation.

Operator Ignore skips denied operations. Error and unknown actions reject
the current verdict through `failureModeAllow`. A response trailer uses
`response_trailer.rs`'s private candidate map and commits only after final
validation. [Earlier valid phases](ext-proc-phase-verdict-matching.md) are
never rolled back.

## Alternatives and limits

Operator lists cannot grant access to protocol-owned names. Ordinary writers
skip protected fields including request Host and pseudo-headers. The response
companion returns `PluginLogMode::Companion` from `UpstreamResponse::log_mode`.
The runtime adds the response-header call duration to the request owner's
`time_cost` without publishing a second log, even for immediate replies.
The owner reports one exchange summary. Keep the
[shared response policy](../../plugin-runtime/regression-guards/response-header-mutation-policy.md)
and stricter trailer rejection including Host. Request Host had been editable,
so the original example of an already ignored request Host was inaccurate.
Do not infer route rewrites or a guarantee of rollback on session write errors.

## Verification and re-evaluation

The object-only regression failed on `[]` before the correction. The expanded
resources suite (94 tests) and gateway suite (304 tests) passed, including
raw JSON and Value decoding, action types in nested request entries, direct
construction with invalid patterns, and both header phases rejecting invalid
actions and denied removals before mode overrides.
The full EdgionPlugins/ExtProc integration run passed
with Go 1.26.10, including `unknown_action_fail_closes`,
`coexist_with_forward_auth`, dynamic restriction and restoration in
`ExtProcTlsPolicyRecovery`, and cache residue checks. Revisit on new mutation phases,
changes to action decoding, header ownership, or mode override ordering.

## Resolution references

- `gw-ext3-06` (P3) — corrected unknown action handling and implemented
  configurable mutation restrictions with phase-specific fixed protections.
