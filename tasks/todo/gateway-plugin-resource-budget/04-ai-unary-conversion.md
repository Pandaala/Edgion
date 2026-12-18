# Account for unary Chat-to-Anthropic conversion in the shared budget

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | refactor | P1 | Gateway plugin resource budgets, phase 2 (04) |

## AI guide summary

Design and implement coordinated admission for the explicitly enabled non-streaming converter. Protect conversions already sent upstream when other plugin categories use the remaining capacity.

## Scope and evidence

[AI startup](../../../edgion-gateway/src/ai/config.rs) defaults the unary memory budget to 256 MiB. [UnaryLimits](../../../edgion-gateway/src/ai/conversion/chat_to_anthropic/limits.rs) derives slots from a conservative per-exchange estimate. [UnaryBudget](../../../edgion-gateway/src/ai/conversion/chat_to_anthropic/budget.rs) carries a reservation into the output owner. Follow the [full-document exception](../../../AGENTS.md#http-body-handling-invariants).

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Map live input, parser, metadata, tool data, serialization and output across dispatch, Hold and final write. Derive a byte charge and define how the existing AI ceiling interacts with the shared total. Reject impossible startup settings. Avoid two independent process allowances for the same allocation.
- [ ] Review the memory design and any transport change separately. Preserve pre-dispatch failure, fixed client-dialect conversion failures, deadlines, cancellation, output lifetime and capacity for already dispatched work. Keep native AI, SSE, retries, quotas and ordinary HTTP unchanged.
- [ ] Test concurrent AI, GraphQL and gRPC saturation, invalid and truncated input, oversized transformed output, dropped writers and cancelled exchanges. Prove release at the last owner and no second upstream operation. Include real unary and streaming control cases.

For behavior changes, add regression tests in the owning crate and update the operator guides in both languages. Preserve the existing access-log and redaction rules.
