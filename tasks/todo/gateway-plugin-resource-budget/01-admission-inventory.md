# Classify Gateway resource limits by the work they protect

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | docs | P1 | Gateway plugin resource budgets, phase 2 (01) |

## AI guide summary

Decide which fixed gates constrain memory, CPU, I/O or external traffic. A semaphore alone does not establish an unnecessary concurrency limit. Produce a reviewable inventory that a maintainer can use when adding a consumer.

## Scope and evidence

Start with [plugin admission](../../../edgion-gateway/src/plugins/resource_budget.rs), [request-body lanes](../../../edgion-gateway/src/request_body/storage.rs) and [AI guard evaluation](../../../edgion-gateway/src/ai/guards/request/evaluator.rs). Search Gateway startup, plugins, AI and request-body code for semaphore creation, atomic admission, rate counters and blocking work. Follow constructors to callers and the last owner, including retired generations.

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Record each distinct gate, its guarded resource, units, default, scope, configurability, acquisition mode, deadline, refusal outcome and release event. Distinguish worker admission, cache single-flight, connection limits and business quotas from working memory.
- [ ] For each gate, recommend keep, resize, replace or remove with a concrete overlap or saturation example and the evidence needed to change it. Identify nested waits and double charging. Treat the protected gRPC workspace as a progress guarantee.
- [ ] Publish the inventory in Gateway architecture knowledge with source symbols and test pointers. Verify representative cases against current code and validate documentation. Runtime changes and a universal HTTP request limit are outside this task.

Keep the evidence reproducible and separate observed results from estimates.
