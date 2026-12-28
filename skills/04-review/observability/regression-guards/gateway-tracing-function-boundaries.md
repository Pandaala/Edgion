---
name: gateway-tracing-function-boundaries
description: Review Rust signature parsing and function attribution in the Gateway tracing checker.
knowledge_type: regression-guards
---

# Gateway tracing diagnostics preserve Rust function boundaries

## Conclusion and scope

The [Gateway tracing checker](../../../../cicd/checks/check_gateway_no_tracing.py)
uses the enclosing function for diagnostics and exact cold registrations under
[log safety rule 3](../../../03-coding/01-log-safety.md). A fixed-size array in
a parameter or return type must preserve that identity. A bodyless declaration
must stay out of the function inventory even when the next item has a body.

## Rationale and evidence

Previously, `_body_span` stopped at the first semicolon in `[T; N]`.
`function_spans` omitted the method, so `scan_source` still reported a direct
tracing call but labeled it `<module>::?`. The scanner now tracks nested
square brackets in lexed source and recognizes a declaration terminator or
body opening only outside them. This covers the `SmallVec<[(u32, u32); 8]>`
return type of `RadixRouteMatchEngine::ordered_candidates` without changing
the cold registry.

## Verification and re-evaluation

The [checker self-test](../../../../cicd/checks/test_check_gateway_no_tracing.py)
passed all 22 cases, including array signatures and a bodyless trait method
followed by a default method. The repository scan reported zero violations
and zero registration errors. Recheck both the function inventory and reported
names when changing signature parsing. This lexical check does not establish
coverage of arbitrary Rust syntax or macro expansion.

## Resolution references

- `gateway-tracing-guard-array-signature` (2026-12-28, fixed).
