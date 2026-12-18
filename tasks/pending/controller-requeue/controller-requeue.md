# Controller dependencies and requeue

## Meta

| Key | Value |
|---|---|
| Created | 2026-12-18 |
| Status | completed |
| Type | refactor |
| Priority | P1 |
| Issue | ctrl-proc-05 |

## AI guide summary

Preserve Gateway API behavior, the single worker per kind and notification ordering. Keep authority separate from subscription. Never expose resource contents in scheduling, logs or metrics. Implement one task per commit with two independent multi-reviewer rounds and project checks. Do not push.

## Scope and acceptance

The [analysis](../../review-architecture-2026-12-18-controller-requeue/INDEX.md) describes the baseline. Limit changes to Controller dependency management and its evidence. No new protocol or public configuration.

### 01-namespace-selector · Refresh L4 routes on Namespace label changes

P1 · bugfix · completed

The new test failed on the old TCPRoute filter. After the fix 101 selected tests passed, including the three L4 protocols and queue drain. Both review rounds passed. The local Kubernetes API was unavailable, so no live traffic result is claimed.

Extend the existing Kubernetes selector fan-out to TCPRoute, UDPRoute and TLSRoute. Verify label revocation and recovery with stable listener configuration, relist and bootstrap. Keep ACME separate.

### 02-convergence · Exercise queue convergence and dependency recovery

P1 · test · completed

19 selected tests passed. A reciprocal wrong-type pair stopped after nine follow-up notifications and recovered after bundle replacement. Both review rounds passed.

Test depth and cycle boundaries, delayed collisions and a reciprocal wrong-type ConfigData dependency through the actual processor. Verify finite work after root events stop and recovery on a later valid source change.

### 03-route-transitions · Share Route attachment transitions

P2 · refactor · completed

Both review rounds passed. Controller library tests passed (2179 passed, 8 ignored). The selector uses the existing Route kind predicate. No new index or scheduling path was introduced.

Centralize common Gateway registration and finalization operations for all five Route kinds. Preserve early subscription, counts, coalescing, invalid sources and HTTP/gRPC delegation order.

### 04-config-data · Use typed ConfigData owners

P2 · refactor · completed

Controller library tests passed (2179 passed, 8 ignored). After review, 26 targeted tests passed with the added Wasm owner assertion and borrow cleanup. Both review rounds passed.

Migrate every producer and notification consumer to ResourceRef. Preserve bare keys, approval checks, target recreation, cleanup and reset. Retain existing bucket topology.

### 05-service-roles · Encapsulate Service subscription roles

P3 · refactor · completed

Both review rounds passed. Controller library rerun passed (2179 passed, 8 ignored). The initial federation watch replacement failure was also seen in isolation, outside Service processing. The failing assertion did not identify the frame type. No federation change. Eight mirror tests and two Service reference tests passed after review refinements.

Limit Service index operations to forwarding, mirror, policy subscription, lookup and lifecycle purposes. Verify mixed roles, unresolved targets and unchanged forwarding visibility.

### 06-measure · Measure dependency index costs

P3 · investigation · completed

Both review rounds and workspace checks passed. The [benchmark and decision](../../../skills/04-review/handler-requeue/intentional-design/config-data-dependent-lookup.md#index-comparison-for-ctrl-proc-05) cover four synthetic distributions. Keep typed buckets and specialized indexes. Some index registration and runtime reset remain manual. Revisit with representative contention and workload data. No production queue throughput or live Gateway API conformance result is claimed.

Measure current owner cleanup and target fan-out using deterministic synthetic fixtures. Compare indexing alternatives under equal semantics and account for storage, synchronization and maintenance. Merge only with demonstrated benefit and safe semantics.
