---
name: streamed-request-body-admission
description: Use when reviewing streamed request cap accounting, trailer rejection, capture composition, or ordered mirror publication.
knowledge_type: regression-guards
---

# Streamed request admission and publication

## Conclusion and scope

The common request-body hook owns independent cumulative original-input and
final-output physical-cap accounts for monotonic handler-selected requests.
Input admission precedes all processors; output admission follows their ordered
verdicts and precedes WAF, RequestMirror and upstream publication.
Equality is admitted; overflow/excess terminates with generic 413 regardless of
processor fail-open policy. Actual request trailers terminate this path with
400 before synthetic clean EOS. Ordinary and WAF-only trailer behavior is outside
this handler-specific rule.

## Rationale and evidence

`RequestBodyPluginState` owns numeric accounts without adding state to ordinary
requests. `pg_request_body_filter_action` is the single policy boundary; handlers
retain one current event and transport-bounded verdict. Cleanup abandons incomplete
handlers and mirror work. ExtProc marks its request direction done on successful
Complete or terminal failure, so cleanup cannot rewrite an initiating failure or
completed result into cancellation. Already selected downstream responses are
not replaced.

Request EOS may leave future response phases pending on the same Process stream.
Abandonment closes that retained owner immediately, preserving any established
terminal result instead of deferring resource release to logging.

Complete-body cache/pre-read followed by STREAMED can bypass trailer detection
and let a mirror send a stale detached snapshot. `PingoraSessionAdapter` rejects
this combination in either order, including bodyless replay-owner creation.
Protection is runtime across scopes; no static whole-chain validation is claimed.

## Alternatives and limits

The generic read-only request-body observer was removed in res-04
(`assess-request-body-observer-lifecycle`). The original A2A plan assigned
JSON-RPC method observation to that interface. The implementation in
`b4447a1bc` used BodyStorage and a raw scanner instead, and `41267dbcf`
removed A2A. Only tests registered observers at the time of removal.
Keeping the interface required saving plugin names and aliases around every
request plugin and nested ExtensionRef invocation solely for registration.
No throughput gain was measured or assumed.

The request stage still passes names and aliases to PluginLog. The body hook
no longer dispatches an observer per attempt, ResponseCache has no observer
veto, and logging still drains unfinished stream handlers. Mirror retirement
clears only its own source bit. Handler and WAF selection still deny replay.
Reconsider read-only streaming when a concrete consumer needs incremental
bytes without changing replay eligibility. A mutable stream handler disables
replay and cannot provide that contract unchanged.

Do not add per-plugin cap enforcement, a second body cache, a speculative event
queue, or synthetic processor EOS after gateway rejection. Intermediate processor
output remains bounded by the gRPC message limit; the physical final-output cap
is applied after the complete chain. A valid prefix may have reached upstream
before a later cap/trailer rejection; rejection cancels without certifying a
complete upload and does not roll back upstream application effects.

## Verification and re-evaluation

For res-04, 1,593 Gateway library tests passed with filters `request_body`,
`pg_logging`, `response_cache::`, `gateway_api_filters::extension_ref`,
`session_adapter::`, `plugin_runtime::`, `plugins::http::dsl::`, `request_mirror`,
`routes::http::proxy_http::`, `ctx::plugin_request_state_tests`,
`ordinary_context` and `context_size_under_budget`. They cover final mirrored
bytes, replay restrictions after EOS, cache eligibility, nested plugin logs
and terminal cleanup. No end-to-end or throughput measurement was made.

The hook unit tests exercise independent cumulative caps, fail-open retention,
ordered backpressure, final mirror bytes, terminal chain cleanup and EOS outcomes.
Session adapter tests cover both complete-capture composition orders and bodyless
mutation refusal. ExtProc integration checks two noncommutative byte transforms
and exact mirror/backend parity over H1/H2; Transport checks trailer rejection in
all four downstream/upstream protocol pairs. Fresh command outcomes are recorded
in the task implementation record after verification.

Re-evaluate if complete-body/streamed composition is designed explicitly, the
trailer transport contract changes, or processor run-ahead is introduced.
