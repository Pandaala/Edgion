---
name: condition-regex-list-isolation
description: Review MatchCore regex list semantics, syntax diagnostics and activation on configuration changes.
knowledge_type: regression-guards
---

# Independent regex list items in shared conditions

## Conclusion and scope

`keyMatch`, `jwtClaimMatch` and `mtlsMatch` match a candidate against any exact
value or any independently parsed regex. Inline flags, comments and capture
names belong to one pattern. Every pattern must be valid. `caseSensitive`
affects only exact values. The consumer still applies its existing negation
and missing-value rules. See [condition execution](../../../01-architecture/02-gateway/05-plugin-system.md).

## Rationale and evidence

In `edgion-resources/src/resources/edgion_plugins/conditions.rs`, joining
patterns with a bare pipe let `(?i)^/public/` change a following `^/Admin$`
to match `/admin`. Separate fragments `(a` and `b)` also compiled together.
Wrapping each string in parentheses still mishandles a trailing extended-mode
comment and duplicate capture names across items.

`ConditionSet::compile` dispatches through `Condition::compile` to
`MatchCore::compile`. Each compilation clears the old matcher and builds one
`RegexSet` from the nonempty list. Only a syntax failure triggers a search for
the offending item. This diagnostic pass limits program construction with a
zero size budget and checks only syntax errors. An earlier size error cannot
mask the invalid item's one-based position. The diagnostic omits pattern text.
A failed list never supplies a partial matcher. Recompilation also discards
the old exact-value set when the new list shrinks to the hashing threshold or below
or disappears.

`ConditionSet::compile` clears invalid regexes on its working copy. Validating
that copy afterwards produced a spurious missing-payload error. For entry,
body and dye conditions, the Controller validates the source and the Gateway
validates before compiling in place. Both report regex errors first and keep
independent structural errors.

## Alternatives and limits

The Controller validates active conditions for status. The Gateway independently
compiles them before publication and seals an invalid active entry fail-closed.
[Disabled entries](disabled-entry-conditions-not-compiled.md) remain inert.
The runtime-only set is rebuilt after deserialization. Request evaluation uses
`is_match` without a per-item loop or compilation. The
[engine limits decision](../../deserialization/intentional-design/plugin-config-regex-dfa-size-limit.md)
still applies to the set as a whole. CORS origin regexes and TLS SAN matchers
have separate configuration contracts.

## Verification and re-evaluation

The first three `regex_list_` tests in `conditions_test.rs` failed against the
prior implementation and passed with the set. They cover flag and comment
isolation, reused capture names, invalid fragments, indexed errors and stale
matcher removal. A separate probe of `compile_regex_set` confirmed that
`\w{1000}` alone reports the engine size limit and adding `(` as the second
item reports a syntax error at item 2.

The original 67 targeted Resources tests passed across conditions, RequestRestriction
and RequestAccessPolicy, including the mixed size/syntax regression. On the
local shared topology, all 33 PluginCondition cases and the CorsValidation
dynamic scenario passed. With `["(?i)^get$", "^options$"]` in the plugin's skip
condition, GET skipped CORS and OPTIONS still received the preflight response.
Updating to `["(GET", "OPTIONS)"]` produced `Accepted=False` and HTTP 500 for
both methods. Restoring the valid condition restored both behaviors. This
exercise covers filesystem-backed configuration, with no Kubernetes run.

The extended CorsValidation case includes `values: ["GET"]` alongside the
invalid list. This keeps the payload nonempty even after error cleanup, so
the test checks rejection on the regex error alone. The Gateway condition
error matrix checks diagnostics for all three placements. A separate test
combines a bad regex with a genuinely empty second condition. Both tests
failed before the diagnostic fix and passed afterwards. The extended scenario
passed on the local filesystem topology. Both binaries reported item 1
without a missing-payload error or raw pattern text.

Recheck when changing the regex engine, the condition compiler or how plugin
generations are published.

## Resolution references

- `res3-03` — fixed shared condition regex list compilation.
