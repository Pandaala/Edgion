# IMPROVE-GATEWAY-07 — Build the AI request candidate list without temporary vectors

- **ID** IMPROVE-GATEWAY-07
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-gateway/src/ai/http/proxy.rs:481-556`, `edgion-gateway/src/ai/runtime/backend_store.rs:184-192`

## Summary

Build `AiPlanCandidate` entries from the captured backend snapshot without staging two intermediate collections.

## Details

An AI request reaching planning collects `candidate_specs`, materializes `resolved` with `get_many_by_key`, then zips them to construct the final vector. The snapshot helper only maps `get_by_key` in input order. The unknown-model passthrough predicate needs only the weight and optional resolved backend.

## Impact

Each nonempty plan materializes two additional sequences of candidate metadata and handles. Both are bounded but unnecessary for the final plan.

## Suggested fix

Use the same captured snapshot to resolve each eligible specification while constructing the final vector. Evaluate passthrough over borrowed final entries before model resolution. Preserve the original backend index, weight slot, filtered order, missing backends, zero weights, policy and outlier captures and owned plan keys. Size storage conservatively. Keep preflight, composite accounting, continuation and promotion checks distinct.

## Acceptance and verification

- Run `cargo test -p edgion-gateway --lib ai::`. Retain backend snapshot order and missing-slot tests, passthrough short-circuiting, generation skew, continuation bindings and dispatch across refresh.
- Compare plans for filtered, missing, zero-weight and fully populated routes. Confirm neither staging collection is rebuilt elsewhere. Check allocation behavior for sparse and full plans.

## Notes

Follow `skills/04-review/ai-routing/regression-guards/precompiled-backend-lookup-keys.md`. Avoid fresh per-entry store loads. Removing the public snapshot helper is outside this task.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
