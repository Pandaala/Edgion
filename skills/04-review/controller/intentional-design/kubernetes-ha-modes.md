---
name: kubernetes-ha-modes
description: Review proposals to remove a Kubernetes HA mode or change the default configuration publisher.
knowledge_type: intentional-design
---

# Kubernetes HA modes and configuration publication

## Conclusion and scope

The maintainer chose to keep both [Kubernetes HA modes](../../../01-architecture/01-controller/03-config-center/02-kubernetes/01-ha-mode.md)
and the `leader-only` default. This accepts the cold handoff and the cost of
maintaining two lifecycles. It makes no failover latency guarantee.

## Rationale and evidence

In `edgion-controller/src/conf_mgr/conf_center/kubernetes/center.rs`,
`run_leader_only_lifecycle` waits for leadership before starting resource
watchers. Only the leader builds the serving cache. During handoff, connected
Gateways retain applied configuration while the successor initializes and
they reconnect and relist subscribed kinds. New updates can be delayed.
[Graceful Lease release](../../concurrency/regression-guards/leader-lease-release-on-shutdown.md)
can avoid waiting for expiry.

With `all-serve`, each replica runs watchers and maintains a cache.
`run_serving_flow` keeps serving across Lease loss and stops leader jobs.
This preserves configuration delivery on healthy connections at the cost
of additional watches, cache memory and independently progressing replicas.
The [fleet inspection contract](../../../01-architecture/03-controller-gateway-link/03-fleet-sync-status.md)
compares applied versions only within one server generation. Switching
replicas can expose a lagging snapshot. Neither mode guarantees atomic
updates across resource kinds.

## Alternatives and limits

Making `all-serve` the sole mode would remove Kubernetes support for
[in-memory credential publication](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/credential-injector.md#in-memory-publication).
`KubernetesCenter::new` sets `ControllerRuntime.single_publisher` to false
in that mode. The LinkSys handler rejects `publication.persist: false` with
`UnsupportedHaMode` and skips credential source registration.

Both modes currently run [Pod label preflight and reconciliation](../../concurrency/regression-guards/leader-pod-label-tick-resync.md).
Moving Gateway traffic to the all-pods Service alone would leave another
consumer of the leader address. In `edgion-controller/src/api/mod.rs`,
`trigger_conf_sync_rotate` returns 409 on `NotLeader` and directs operators
to the `edgion-controller-leader` Service.

## Verification and re-evaluation

Source inspection confirmed the mode selection and publication paths.
Nine targeted Controller unit tests passed, covering provider withdrawal
and retention, leadership signals, credential admission
and memory publication, rotation decisions, Lease shutdown and label handling.
No live cluster handoff or cross-replica rollback was measured.
Revisit if measured handoff delays exceed an update deadline, replica skew
affects traffic, or credential publication and leader routing requirements change.

## Resolution references

- `ctrl-center-05` (P3). The maintainer declined the proposed consolidation
  after reviewing the availability and consistency tradeoffs.
