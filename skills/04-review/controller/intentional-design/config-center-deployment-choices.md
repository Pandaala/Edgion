---
name: config-center-deployment-choices
description: Review the deployment roles and maintenance costs of the three Controller configuration centers.
knowledge_type: intentional-design
---

# Configuration center deployment choices

## Conclusion and scope

Keep all three Controller backends. `ConfMgr::create` selects one implementation
of `ConfCenter` from `conf_center.type`. Kubernetes uses the cluster API,
FileSystem supports a single Controller with local YAML, and etcd supports
[active-passive Controllers on bare metal or VMs](../../../../docs/en/ops-guide/configuration/controller-config.md).
This choice concerns Controller configuration storage only.

## Rationale and evidence

Removing etcd would leave standalone deployments without a shared configuration
store and automatic Controller failover. `EtcdCenter::start` passes a leadership
handle to `CenterBase::run_lifecycle_gated`. FileSystem runs that lifecycle
without an election. Kubernetes has separate leader-only and all-serve flows.
The [shared processing model](../../../01-architecture/01-controller/03-config-center/00-overview.md)
keeps the workqueue and resource processor common across these deployments.

## Alternatives and limits

Retaining these modes costs separate verification of watches, status persistence
and write authority. The scope review declined both removal and a new common
single-writer abstraction. The local workers still differ on requeue:
FileSystem can reread disk while etcd reads the watch-fed raw store. The
[etcd leadership check](../../concurrency/intentional-design/etcd-leadership-gate-not-fenced-at-txn.md)
still permits an in-flight write to outlive a lease.

Two independent read costs remain unchanged. FileSystem `scan_source` scans
matching files for every page and count within its scan budgets.
`nested_ext_ref_usage` requests all EdgionPlugins with `None` for pagination
before limiting examples. Neither cost depends on keeping etcd.

## Verification and re-evaluation

Source review traced the factory, lifecycle, workers and read paths. The
[failover scenario](../../../../edgion-tests/integration/scripts/integration/etcd_leader/run_etcd_leader_failover.sh)
covers Gateway delivery after takeover. It was not run for this decision.
Revisit backend scope if standalone HA requirements change or an equivalent
replacement exists. Reassess shared processing if a reproducible divergence
appears, and evaluate query costs separately using measured workloads.

## Resolution references

- `ctrl-center-08` (P3, 2026-12-28) — the owner chose to close the scope
  proposal without implementation, retaining the maintenance tradeoff.
