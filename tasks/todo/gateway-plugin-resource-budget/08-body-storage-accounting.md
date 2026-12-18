# Verify BodyStorage and plugin memory ownership at handoff

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | docs | P2 | Gateway plugin resource budgets, phase 2 (08) |

## AI guide summary

Make the boundary between retained request payload and plugin scratch explicit. Detect overlapping charges, uncharged copies and any capacity cycle before considering a common process envelope.

## Scope and evidence

[Storage admission](../../../edgion-gateway/src/request_body/budget.rs) and plugin working memory share [checked counters](../../../edgion-gateway/src/capacity.rs) with independent balances. [Storage ownership](../../../skills/04-review/http-body/regression-guards/request-body-aggregate-budget.md) covers snapshots and late I/O. Storage has distinct scan and I/O lanes.

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Trace memory, disk spill, materialization, mutation, replay and exported slices through GraphQL, REST adaptation and transcoding. Record when shared backing survives a small slice and when copies need additional capacity.
- [ ] Test tight independent budgets, spill overlap, failed replacement, old and new generations, late completion and cancellation. Check that neither side waits for capacity held by the other and that rejected mutations preserve the previous request body.
- [ ] Deliver a documented ownership table and regression tests. Keep disk, file, capture and blocking-work limits separate. No response BodyStorage, second request cache or automatic merger of the storage pool. Propose any broader configuration change separately.

Keep the evidence reproducible and separate observed results from estimates.
