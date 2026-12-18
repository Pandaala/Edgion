# Measure mixed plugin load and validate default sizing

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | docs | P1 | Gateway plugin resource budgets, phase 2 (09) |

## AI guide summary

Establish reproducible evidence for tuning shared capacity and category ceilings. Distinguish memory admission failures from upstream latency, CPU contention and application quotas.

## Scope and evidence

Start with [process configuration](../../../docs/en/ops-guide/configuration/gateway-config.md#plugin-working-memory) and [gRPC accounting](../../../skills/04-review/h2-grpc/regression-guards/grpc-json-transcoder-admission-and-outcomes.md#memory-and-time-ledger). The current process reserves 26 MiB for response progress, charges 32 MiB at request conversion, retains 6 MiB during upstream waits and charges 96 MiB per GraphQL evaluation.

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Build a bounded, repeatable workload using the existing integration topology. Exercise small and near-limit requests, delayed unary calls, two long streams, slow readers, GraphQL parsing, cancellation and configuration replacement. Include additional consumers only when available.
- [ ] Compare defaults, constrained totals and asymmetric category ceilings with identical input. Record hardware, allocator, worker count, offered load, throughput, tail latency, refusals by cause, deadline misses and peak RSS. Keep request data out of diagnostics.
- [ ] Prove protected response progress under saturation, complete recovery after drain and unchanged ordinary HTTP behavior. Report reproducible commands and sizing guidance with uncertainty. Leave pressure sampling and global shedding to the existing [overload manager task](../gateway-overload-manager.md).

Keep the evidence reproducible and separate observed results from estimates.
