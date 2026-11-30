---
name: route-parent-status-overflow
description: Use when reviewing Kubernetes HTTPRoute or GRPCRoute status writeback at the parent list limit.
knowledge_type: intentional-design
---

# Accepted stale Route status at the parent list limit

For `route-parent-status-capacity`, the maintainer accepted the risk of stale
Kubernetes diagnostics when protected history and current parents together exceed
32 entries. The decision avoids adding slot allocation to Route status writeback
for this narrow case. Production frequency has not been measured.

For example, an HTTPRoute or GRPCRoute has 31 foreign status entries and one
Edgion entry for Gateway A. The operator replaces a foreign reference with an
Edgion Gateway B and invalidates all rules. The spec still has 32 references.
[`native_status_projection`](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/status_ownership.rs)
preserves all 31 foreign entries and appends the computed entries for A and B.
The [Kubernetes writer](../../../../edgion-controller/src/conf_mgr/conf_center/kubernetes/resource_controller.rs)
submits the complete list in one patch. Its 33 entries exceed the
[vendored CRD limit](../../../../config/crd/gateway-api/gateway-api-standard-v1.6.2.yaml),
so even A's update fails. An operator can still see the previous generation's
`Accepted=True` after the Controller has locally rejected A.

The alternative considered was to refresh existing owned entries first and
allocate spare slots deterministically to new parents. Any future implementation
should keep the limit in writeback, preserve [foreign entries](../mandatory-design/foreign-status-entry-preservation.md)
and keep local acceptance, listener grants and counts independent of free slots.
This decision covers Route diagnostics only. Policy ancestor admission has its
own [capacity contract](../regression-guards/canonical-parent-status-ownership.md#policy-final-capacity-arch-106).

The evidence comes from the projection, writer and CRD. No live cluster
reproduction or production incident was established in this review. Revisit if
operators encounter stale conditions at capacity or rely on the freshness of
those conditions for automated rollout decisions.
