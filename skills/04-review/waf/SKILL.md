---
name: review-waf
description: Review knowledge for the native WAF engine and its SecLang operators.
---

# WAF review knowledge

Read [routing and classification](../knowledge-routing.md) before changing a rule.
Check the current compiler, transaction, and detector code before applying a past conclusion.

## Mandatory design

- [Engine trust boundaries and the gateway contract](mandatory-design/engine-trust-boundaries-and-gateway-contract.md)
- [Request body parser outcome in SecLang](mandatory-design/request-body-parser-outcome.md)

## Review evidence

- [Known bypass-class audit (2026-11)](review-evidence/known-bypass-class-audit-2026-11.md)

## Regression guards

- [Semantic folds commit only surviving transformation indices](regression-guards/semantic-transformation-reset-output.md)

- [Form decoding borrows unchanged scratch](regression-guards/form-decoder-borrowed-scratch.md)

- [Static tags select validated whole units before compilation](regression-guards/static-tag-selection-before-compilation.md)

- [JSON inspection uses one grammar pass and bounded selected retention](regression-guards/fused-json-inspection.md)
- [Native XML inspection preserves bounded parsing and ordered effects](regression-guards/native-xml-inspection.md)
- [Multipart boundary discovery stays linear](regression-guards/multipart-boundary-search-bounded.md)
- [Native injection operators use bounded detection and transaction semantics](regression-guards/native-injection-operators-use-bounded-detection.md)
- [Marker-free backslash decoders stay borrowed](regression-guards/transform-marker-free-decoder-borrowing.md)
- [Whitespace transformations preserve byte 0x85](regression-guards/whitespace-transformation-byte-set.md)
- [htmlEntityDecode follows the libmodsecurity reference boundaries](regression-guards/html-entity-decode-reference-semantics.md)
- [Regex scratch builds its VM cache lazily; capture programs decide without capture tracking](regression-guards/regex-boolean-scratch-lazy-vm-cache.md)
- [Chain ordinary work accumulates across members and branches](regression-guards/chain-ordinary-work-accumulates-per-unit.md)
- [Selected WAF control actions are request scoped](regression-guards/request-scoped-control-actions.md)
- [Numeric operators treat a non-numeric operand as zero](regression-guards/numeric-operators-non-numeric-operand-as-zero.md)
- [Rule units stage TX edits in place with an undo journal](regression-guards/tx-unit-staging-in-place.md)
- [TX literal and regex targets walk TX entries directly](regression-guards/tx-selection-direct-walk.md)
- [Named WAF profiles publish one validated generation](regression-guards/named-profile-selection-and-bundle-publication.md)
- [Front-end dedupe, selector scans and nested quantifiers are charged before work](regression-guards/frontend-dedupe-and-selector-scans-are-charged.md)

## Intentional design

- [Message actions in raw streaming and prefix inspection](intentional-design/raw-stream-message-eligibility.md)
- [Phrase matcher search scope](intentional-design/phrase-matcher-search-scope.md)
- [Controller compilation on reconcile and Gateway generation sharing](intentional-design/compiled-generation-sharing-scope.md)
- [Rule-ID exclusions in route-specific WAF policies](intentional-design/rule-id-exclusion-scope.md)
- [Per-unit scope of ordinary rule work budgets](intentional-design/ordinary-rule-work-budget-scope.md)
- [Retain bounded geometric growth for JSON token scratch](intentional-design/json-token-geometric-growth.md)

## Reviewed optimization design

The historical optimization specification
(`tasks/pending/waf-optimization-design/01-spec.md`) and its serial plan described
candidate work; those task records are absent from the current tree. The regression guards above record
current implementation boundaries; design approval alone does not establish
implementation or measured adoption. The fused JSON guard records the narrower
contiguous-input implementation and its verification limits.

## Untracked validation and optimization

The request-path optimizations formerly tracked as `tasks/todo/waf-06`
(borrowed marker-free decoders), `waf-15` (lazy boolean-regex VM cache) and
`waf-21` (static SQLi delimiter tables) were completed in the 2026-11-07
optimization pass and are recorded by the guards above. The 2026-11-07 second
pass added a crate-level transaction benchmark over the supported CRS bundles
(`edgion-waf/tests/benches/transaction_crs.rs`) and took a local sampling
profile with it; that is crate-level evidence, not gateway-level measurement.
Three measured request-path changes followed: `dda14f1cd` (capture regexes
decide without capture tracking,
[regex scratch guard](regression-guards/regex-boolean-scratch-lazy-vm-cache.md)),
`c26ae71fc` (rule-unit TX staging in place,
[TX staging guard](regression-guards/tx-unit-staging-in-place.md)) and
`9ddd70ff9` (direct TX walk for TX selectors,
[TX selection guard](regression-guards/tx-selection-direct-walk.md)).

The [2026-11 audit](review-evidence/known-bypass-class-audit-2026-11.md)
records the original `waf5-*` findings and subsequent review evidence.
The following were deliberately dropped, not completed: representative Gateway
performance measurement, Kubernetes admission/reload validation (including the
audited language-selection profiles), and x86-64 hardware verification. Do not
cite them as passed; if needed, gather fresh evidence via the
[testing guide](../../05-testing/01-integration-testing.md).

Speculative optimizations (shared raw/structured body inspection, native SIMD
phrase search, premultiplied DFA state identifiers) are likewise untracked.
Open one only when measured profiling attributes a material cost to that area;
none of these are acceptance gates for the delivered request WAF.
