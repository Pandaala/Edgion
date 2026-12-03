---
name: controller-06-gatewayclass-egc-no-gateway-requeue
description: Separate GatewayClass ownership invalidation from parametersRef status propagation and data-plane listener reconstruction.
knowledge_type: intentional-design
---

# Class ownership requeues do not propagate parameter status or rebuild listeners

## Current decision

Kubernetes Gateway ownership depends on the class owner and published incarnation.
Shared listener admission also depends on the published class's parameter selection
and its selected EGC's published existence. Changes to either input wake matching
raw Gateways after publication or withdrawal. Class status-only changes leave the
Gateway queue untouched. The class continues to own parameter diagnostics, while
data-plane consumers own listener reconstruction and runtime policy updates.

## Ownership mechanism

`GatewayClassOwnership` pairs the configured controller name with the selected
class in Kubernetes. `GatewayClassHandler::filter` accepts only that pair.
`GatewayHandler::filter` additionally requires a matching raw class owner and a
nonempty raw UID equal to the class already published by this deployment.
It does not compare generation or require `Accepted=True`.

Raw ownership alone can authorize a briefly owned incarnation which disappears
before its class worker ever publishes it. The published-UID requirement closes
that coalescing hole. Losing eligibility uses the processor's normal deletion
path to clear refs, listener registrations and cached Gateway.

The class worker compares the new incarnation and validated parameter selection
with the previously published class, including on dependency-driven requeues.
First publication, a changed input or withdrawal scans Gateway `raw_keys`,
selects matching `gatewayClassName`, and calls `ctx.requeue` after the cache mutation.
EGC changes requeue owned raw classes that currently select that EGC. On its
first publication or withdrawal the EGC also wakes raw Gateways whose published class selects it. A raw class can temporarily select another EGC while a class edit is queued.
Scanning processed keys would omit previously rejected Gateways and break
missing-class recovery. The existing single queue/worker and dirty-key behavior
handle unpublication while a Gateway is already being processed. No API IO,
timer, second queue, dependency map or retry loop is added to handlers.

FileSystem/etcd preserve controller-name-only GatewayClass filtering and unscoped
Gateway handling. In Kubernetes, disabling the GatewayClass watcher fails closed
for Gateway processing. Independent deployments need distinct classes; replicas
sharing a class and controller identity need the same election domain and
configuration view. This is not fencing for arbitrarily overlapping deployments.

## Retained rationale

The data plane consumes GatewayClass and EGC independently through conf_sync.
Runtime policies with hot reload publish their own immutable snapshots; fields
frozen during listener construction still need their explicit restart/reload
contract. Controller ownership requeues cannot implement listener reconstruction.

Parameter errors remain visible on GatewayClass rather than copied into Gateway
conditions. Changing that propagation policy is a separate feature, not a
consequence of adding an ownership dependency.

## Evidence and re-evaluation

Implementation: `handlers/{gateway,gateway_class,edgion_gateway_config}.rs` and the contextual
eligibility/deletion path in `resource_processor/processor.rs`.
Controller-local coverage: `edgion-controller/tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/mod_test/gateway_ownership_tests.rs` checks
missing/deleted/recreated classes, independent owners/classes, namespace filtering,
unpublished raw incarnations, UID/generation/Accepted boundaries, in-flight
unpublication, cleanup and repeated status echoes. These tests do not start a
Kubernetes server or prove convergence for overlapping independently elected writers.

The `trust_list_changes_only_notify_current_consuming_classes_when_the_diagnostic_changes`
regression checks class-only diagnostic requeues, selection changes and UID replacement.
The `shared_admission_ignores_unconstructible_class_and_recovers_through_published_config_queues`
regression checks shared listener admission after EGC publication and withdrawal.

Historical verification on 2026-09-21 for the original ownership correction: 796 resource-processor tests
(including seven ownership/publication regressions), 20 Kubernetes resource-controller
tests, and `cargo check -p edgion-controller --all-targets` passed. Formatting,
agent-doc validation and `git diff --check` passed. Independent read-only final review
reached LGTM. These results do not include a live Kubernetes deployment.

Re-evaluate when class ownership, cache publication order, raw-key enumeration,
workqueue dirty handling or Gateway parameter-status propagation changes.

## Resolution references

- `controller-06` (2026-05-29): historical rejection of parameter-only Gateway
  requeues; its no-ownership-dependency premise is now superseded.
- `controller-07` (2026-06-01): EGC-to-GatewayClass parameter revalidation.
- `CAND-P2-1`: Gateway ownership and class lifecycle invalidation correction.

Related: [requeue inventory](../../../01-architecture/01-controller/06-requeue-mechanism.md),
[status concurrency](../../status/regression-guards/kubernetes-status-snapshot-concurrency.md),
[request-body hot reload](../../http-body/mandatory-design/request-body-policy-egc-hot-reload.md).
