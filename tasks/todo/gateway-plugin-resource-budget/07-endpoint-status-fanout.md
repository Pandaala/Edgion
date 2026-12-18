# Bound AllEndpointStatus by actual fan-out and response work

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | refactor | P2 | Gateway plugin resource budgets, phase 2 (07) |

## AI guide summary

Evaluate the fixed three-request gate separately from outbound concurrency, request rate and aggregation memory. Small and large endpoint sets impose different costs.

## Scope and evidence

[AllEndpointStatus](../../../edgion-gateway/src/plugins/http/all_endpoint_status/plugin.rs) waits up to five seconds for GLOBAL_CONCURRENCY and returns 503 on timeout. It also has a rate gate and a per-request fan-out semaphore. [Resource bounds](../../../edgion-resources/src/resources/edgion_plugins/plugin_configs/all_endpoint_status.rs) cap endpoint selection at 50.

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Trace admission through endpoint selection, outbound calls, body caps, accumulated results, JSON serialization and downstream writes. Compare single-endpoint and maximum fan-out requests with fast and slow peers.
- [ ] Choose an explicit aggregate outbound bound, and account for retained bytes separately if needed. Evaluate whether the whole-request gate can shrink in scope or be removed. Preserve rate policy, endpoint validation, TLS identity, egress rules and the wall timeout.
- [ ] Test simultaneous routes, timeout and partial results, cancellation during fan-out, large results, slow writers and recovery. Assert the actual peak outbound count and memory bound, plus stable client status and no leaked work. Document any changed operator defaults.

For behavior changes, add regression tests in the owning crate and update the operator guides in both languages. Preserve the existing access-log and redaction rules.
