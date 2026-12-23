---
name: in-flight-list-at-retirement
description: Review unary List publication across Controller instance retirement.
knowledge_type: regression-guards
---

# A retired instance cannot publish a cleared List

## Trigger and scope

L1 supersedes the conf-sync-02 decision accepting a temporary withdrawal.
The old decision assumed a valid relist would restore forwarding. Losing a
Gateway with no remaining route can detach the TCP proxy's original manager
permanently. The fix applies to every kind on the unary List RPC.

[FS and etcd teardown](../../../../edgion-controller/src/conf_mgr/conf_center/non_kube_common.rs)
withdraws the server before draining tasks and clearing stores. An admitted
[cold fill](../../../../edgion-controller/src/conf_sync/conf_server/config_sync_server.rs)
can wait on the kind lock across retirement. A successful empty result at
version zero with the old ID can still reach a current client generation.

## Guard and verification

After encoding, [List](../../../../edgion-controller/src/conf_sync/conf_server/grpc_server.rs)
checks the provider still publishes the captured Arc. Absence or replacement
returns `Unavailable` before the [client](../../../../edgion-gateway/src/conf_sync/cache_client/event_dispatch.rs)
can replace its applied snapshot. An ID mismatch at admission still returns
`FailedPrecondition`. A valid empty snapshot still removes resources.

The [cold-fill regression](../../../../edgion-controller/tests/unit/conf_sync/conf_server/config_sync_server_test.rs)
returned a successful `[]` at version zero before the fix. The Controller
conf_server tests passed with withdrawal, replacement, ID mismatch, active
empty and advancing-version controls. The [TCP wire regression](../../../../edgion-gateway/tests/conf_sync_tcp_continuity.rs)
passed with a controlled gRPC peer, the real client and a bound TCP proxy.
It checks same-generation failure, delayed successor Lists, changed backend,
authoritative removal and final cleanup. It does not run a cluster election.

The final lookup establishes snapshot validity at capture. It gives no
lease through delivery, cross-kind atomicity or bound on retry time.
Revisit if retirement clears before withdrawal, reuses an old Arc, or adds
another path for publishing successful Lists.
