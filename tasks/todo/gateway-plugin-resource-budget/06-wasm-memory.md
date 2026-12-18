# Separate Wasm guest memory from execution and compilation limits

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | refactor | P2 | Gateway plugin resource budgets, phase 2 (06) |

## AI guide summary

Decide which Wasm allocations can safely participate in shared admission while preserving the sandbox and allowing ordinary traffic to progress when idle instances remain cached.

## Scope and evidence

[Wasm admission](../../../edgion-gateway/src/plugins/http/wasm/admission.rs) separately limits guest bytes, instances, idle retention, artifacts and preparations. The default guest ceiling alone is 512 MiB. Review [execution lifecycle](../../../skills/04-review/wasm/regression-guards/request-execution-lifecycle.md) and [VM management](../../../edgion-gateway/src/plugins/http/wasm/vm_manager.rs).

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Map linear memory and table growth, host ABI buffers, compiler heap, virtual reservations, idle pooling and retired generations. Identify the point at which each allocation can be refused and when its charge can return.
- [ ] Compare sharing selected byte charges with retaining a separate guest budget. Quantify idle starvation and define a rollback-safe growth policy. Keep guest limits, execution controls, preparation slots, artifact and OCI controls independent. Do not auto-merge both 512 MiB defaults.
- [ ] Deliver a documented decision with measurements and boundary tests for growth failure, traps, cancellation, idle reuse, eviction and reload. If adopting shared charges, verify release after Store destruction, admin accounting, disabled-feature builds and mixed traffic.

For behavior changes, add regression tests in the owning crate and update the operator guides in both languages. Preserve the existing access-log and redaction rules.
