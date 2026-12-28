# IMPROVE-TESTS-01 — Collect optional cache residue samples only for the final report

- **ID** IMPROVE-TESTS-01
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-tests/src/validator/cache_residue.rs:239-268,455-584,602-690,906-927`

## Summary

Keep diagnostic list requests out of ordinary convergence polls.

## Details

Each nonempty snapshot clones the residue map and attempts to fill optional samples before the caller checks the counts and deadline. A Controller storage path can fetch up to 100 pages and a Gateway client-cache path can list a whole kind before selecting up to three names. Only the final report consumes these optional names.

## Impact

Transient residue can cause repeated admin requests and JSON decoding even when the next poll is clean. Slow sampling consumes time that could be spent checking convergence.

## Suggested fix

Separate optional enrichment from collection. Perform it once for the final nonempty snapshot before printing, retaining existing samples. Keep all mandatory reads, response validation, exact ConfigMap and Secret verification, raw and runtime exclusions on every poll. Preserve the existing authenticated and skip-aware requests, staged cleanup and exit decisions. Account for the final diagnostic time separately from convergence.

## Acceptance and verification

- Run `cargo test -p edgion-tests --bin cache_residue`. Add mock request counts for dirty-then-clean and terminal residue sequences. Only the terminal sequence should request optional samples.
- Cover existing verified samples, paginated sources, skipped sides, unavailable optional lists and malformed mandatory stats. Preserve warn/fail status and infrastructure failure handling. Avoid retrying any destructive operation.

## Notes

See `skills/05-testing/02-cache-residue-detection.md` and `skills/04-review/testing/regression-guards/mandatory-integration-gates-fail-closed.md`. Faster sampling can change poll counts near the deadline. Do not promise identical timing.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
