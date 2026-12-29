---
name: chat-output-estimation
description: Use when reviewing fallback output-token estimates for native or translated OpenAI Chat responses.
knowledge_type: regression-guards
---

# Chat output estimation and missing unary usage

## Conclusion and scope

When a Chat stream has no reported usage and supports estimation, sum the decoded
Unicode scalar counts for generated text, reasoning content and tool arguments
across the attempt. Round up once after dividing by four. Splitting the same text
across complete events or changing the model ID leaves the estimate invariant.
For a successful non-streaming Chat JSON document without provider usage, publish
`Unknown` with absent numeric usage and cost. The bounded unary observer validates
and discards content strings while forwarding the document.

## Rationale and evidence

Originally `UsageExtractionProcessor` counted SSE data-field values or the whole
JSON document, and the Anthropic translator counted re-encoded Chat chunks.
Repeating IDs, object keys and empty deltas increased `output_tokens` even when
the provider generated no additional content. Those estimates flow through
`AiUsageShared::accounting_snapshot` into quota, estimated cost and usage-based
routing. The streaming paths now measure the fields already decoded by
`observe_canonical_block` or by the translator handling provider deltas.
Provider-reported usage retains priority. The streaming enforcement accumulator
continues to track output units separately from the estimate.

## Native Chat SSE duplicate fields

The accounting decision for one complete Chat data event separates provider
snapshots, approximate quota units and fallback characters. It complements
[canonical block classification](../../sse/regression-guards/canonical-chat-block-classification.md).
Semantic unavailability alone cannot decide any of the three.

- Provider counters use the last decoded key at each selected level, including
  replacement of the entire `usage` or `prompt_tokens_details` object. This
  preserves the independent JSON value interpretation for numeric snapshots.
  Both prompt and completion must be unsigned integer tokens fitting `u64`.
  Prefer valid nested cached tokens, then the flat read count, then zero.
  Creation defaults to zero. If cache components together exceed input or
  overflow, clear both details and retain the totals. Across events apply
  [component high-water marks](../../ai-routing/regression-guards/streaming-usage-is-a-monotonic-cumulative-snapshot.md).
- Count at most one incremental unit per choice with unique nonempty content
  or at least one unique nonempty tool argument string. Reasoning contributes
  characters only. A repeated decoded output key makes its path ambiguous
  in either order. Selecting a convenient occurrence would charge output
  without an unambiguous source. Repeated `choices` excludes the whole array,
  repeated `delta` excludes that choice, and repeated content, tool calls,
  function or arguments exclude only their respective branches. Other
  qualifying branches and choices still count. Duplicate indices prevent
  fragment addressing but leave independently readable output measurable.
- An ambiguous output path makes the event's character count unavailable.
  Estimating just its readable siblings would treat an incomplete event as a
  complete measurement. Other measured events retain their contribution.
  With no measured characters and no provider report, an unmeasured event
  yields unknown usage. A usable provider report still wins. Null content
  adds zero characters, while present tool arguments require a string.
  Malformed JSON, including trailing garbage, contributes no report or units
  and leaves the event unmeasured.

For example, `"content":null,"content":"x"` alone counts zero units and
cannot establish a character estimate. The old test visitor and its JSON
value oracle count one unit by selecting the last value. That differential
test cannot detect a production accounting regression. This decision covers
native Chat SSE only and changes no parser, quota policy or wire behavior.

## Verification and re-evaluation

`cargo test -p edgion-gateway --lib 'ai::'` passed all 619 selected tests
on 2026-11-21, including the access-log finalization and partial-stream cases.

Check the gateway unit suites for AI usage extraction and Anthropic response
translation when modifying the decoded fields, partial-stream settlement or
fallback eligibility. Cover escaped scalars, choice and tool deltas, event
boundaries, metadata-only events and upstream usage precedence. A valid observed
content prefix can support an estimate on an interrupted stream. An incomplete
or unreadable event with no measured content leaves fallback usage unknown on
both native and translated Chat streams. Complete metadata-only events add zero.
The translator's
[termination gate](gateway-terminated-stream-settles-its-reservation.md)
can exclude the last callback. Revisit unary estimation if the bounded observer
can count generated fields incrementally without retaining the response.

In `tests/unit/ai/accounting/usage_test.rs`, the five `streaming_observer_*`
tests and `openai_incremental_quota_counts_only_semantic_output_deltas` retain
their original checks and also drive framed bytes through
`UsageExtractionProcessor::observe_chunk` and `observe_canonical_block`.
Check raw counters against independent JSON values before normalization,
then check published usage, quota units, characters and snapshot source.
The numeric and content/argument products each cover 8 by 8 inputs, including
the original malformed lone quote and a valid empty string in the latter.
Separate cases check escaped duplicate names, valid siblings, both cache
fallback and clearing, and provider precedence.

For the duplicate-field investigation, all 65 tests selected by
`cargo test -p edgion-gateway --lib -- ai::accounting::usage::tests:: ai::protocols::openai::canonical_sse::tests::`
passed. This verifies local parsing and accounting only. Live provider
behavior and external billing remain outside the test scope.

The test-only `legacy_usage_observer.rs` owns the visitor and unit oracle.
Its four `ignore_json_value_except_*` macros use `ignore_json_scalars` and
`ignore_json_containers` under `tests/support/ai/accounting/usage_test/`.
All six remain in use. The duplicate-output difference precludes a claim of
equivalence or removal based on these tests. Revisit if decoded key lookup,
quota qualification, estimation eligibility or test ownership changes.

## Resolution references

- `gw-ai3-02` — corrected output estimation for missing provider usage.
- `ai-usage-duplicate-field-accounting-contract` — production coverage gap
  corrected with the selected duplicate-field accounting contract.
