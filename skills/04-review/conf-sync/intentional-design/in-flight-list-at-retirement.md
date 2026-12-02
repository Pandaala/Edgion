---
name: in-flight-list-at-retirement
description: Use when reviewing an admitted List that overlaps FS or etcd iteration teardown.
knowledge_type: intentional-design
---

# In-flight List during FS or etcd retirement

## Conclusion and scope

For conf-sync-02, the maintainer accepted temporary route withdrawal during this teardown race and declined a code change. The trigger requires a relist to overlap retirement. Recovery requires a later valid snapshot that contains the routes to be applied successfully. Recovery time has no established upper bound.

## Rationale and evidence

[FS and etcd teardown](../../../../edgion-controller/src/conf_mgr/conf_center/non_kube_common.rs) withdraws the server, drains backend tasks and clears its stores. An admitted [List RPC](../../../../edgion-controller/src/conf_sync/conf_server/grpc_server.rs) retains its server reference. A cold [List](../../../../edgion-controller/src/conf_sync/conf_server/config_sync_server.rs) waiting on the per-kind fill lock can read the cleared store and return an empty list with version zero and the old server ID. If the local channel generation is still current, the [Gateway](../../../../edgion-gateway/src/conf_sync/cache_client/event_dispatch.rs) applies the list and removes the routes of that kind.

## Alternatives and limits

The decision avoids adding coordination between retirement and snapshot acquisition for this narrow interleaving. A future fix could preserve an already captured snapshot or return a retryable failure for the retired read. Genuine empty snapshots from the active server must still remove routes.

## Verification and re-evaluation

The decision is based on source inspection. Revisit if operators observe route withdrawal during reload or failover, or if serving the last valid routes throughout controller turnover becomes a requirement. A deterministic test can hold the per-kind fill lock while retiring a seeded store and exercise a genuine empty snapshot as a control.
