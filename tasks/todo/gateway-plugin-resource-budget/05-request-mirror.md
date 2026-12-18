# Coordinate RequestMirror payload bytes with foreground traffic

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | refactor | P2 | Gateway plugin resource budgets, phase 2 (05) |

## AI guide summary

Bound retained mirror data across routes without allowing background traffic to consume the capacity needed by the original request.

## Scope and evidence

[Mirror admission](../../../edgion-gateway/src/plugins/http/request_mirror/budget.rs) has separate task and byte gates. The [ownership ledger](../../../skills/04-review/request-mirror/regression-guards/mirror-resource-budgets.md) covers process and instance limits, isolated snapshots and stream chunks. Check [dispatch](../../../edgion-gateway/src/plugins/http/request_mirror/plugin.rs) through detached completion.

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Distinguish storage-owned snapshots from retained copies. Map global and local byte reservations, queue capacity and task concurrency. Keep independent task, queue and outbound limits.
- [ ] Design a bounded mirror share or equivalent foreground protection before adding shared charges. Reserve owned bytes before copying, unwind partial reservations and keep capacity charged after dequeue until the last payload reference drops. A rejected mirror must leave the primary exchange intact.
- [ ] Test stream and snapshot paths under local, global and plugin pressure, queue full, cancellation, late completion and overlapping reload generations. Verify unchanged primary status and body, bounded foreground interference and complete release. Run RequestMirror integration coverage.

For behavior changes, add regression tests in the owning crate and update the operator guides in both languages. Preserve the existing access-log and redaction rules.
