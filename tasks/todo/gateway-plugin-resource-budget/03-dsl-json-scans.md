# Review the extra permit on DSL owned-string JSON scans

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | refactor | P1 | Gateway plugin resource budgets, phase 2 (03) |

## AI guide summary

Determine whether the extra 32-permit gate for json_get(Str) protects a distinct resource and eliminate redundant waiting where that is safe.

## Scope and evidence

[JsonPathScanner::scan_owned](../../../edgion-gateway/src/plugins/http/dsl/lang/body_scanners.rs) awaits JSON_SCAN_LIMITER and then [run_blocking_scan](../../../edgion-gateway/src/request_body/storage.rs) awaits the shared scan lane. Both currently allow 32 jobs. Body scans already use a [single blocking job](../../../skills/04-review/dsl/regression-guards/json-body-scan-single-blocking-job.md).

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Compare the lifetime of queued input, live decoded keys, parser scratch and selected output for strings and body snapshots. Identify any fairness role of the outer permit. Keep blocking work bounded independently of memory.
- [ ] Remove a redundant gate only after checking contention and cancellation. Charge demonstrable incremental working memory through the shared budget before allocation, with ownership tied to the blocking closure until it actually finishes. Avoid adding a second gate to Body scans.
- [ ] Test mixed string and spilled-body work, cancellation before admission and after spawn, duplicate decoded keys, overflow and exact DSL results. Verify no extra job or body copy. Preserve existing script-visible error semantics and validate with the DSL integration suite.

For behavior changes, add regression tests in the owning crate and update the operator guides in both languages. Preserve the existing access-log and redaction rules.
