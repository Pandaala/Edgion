---
name: list-response-deadline
description: Per-kind snapshot recovery when a List body stalls on a healthy channel.
knowledge_type: regression-guards
---

# Complete per-kind List response deadline

`conf-sync-04-list-response-body-deadline` identified a resource List that could
wait indefinitely after receiving response headers. Metadata could still flow
on the same channel, leaving the generation token live and the retry loop waiting.
The [endpoint timer](../../concurrency/review-evidence/conf-sync-watch-endpoint-timeout.md)
and the receive size limit each cover a different failure.

The Gateway applies the positive process setting `gateway.conf_sync_list_timeout`
(default `30s`) to each unary `client.list` in `ClientCache::list_and_reset`.
A deadline while waiting for the message or trailers returns before payload
decoding and publication. The existing per-kind loop backs off and retries.
Initial readiness still requires a successful List. During a relist the last
published route table continues to serve. The timer is per attempt, so a
persistently slow link can require a larger budget for large snapshots.
Resource Watches can remain idle and channel retirement can interrupt a List.

The [HTTP/2 regression](../../../../edgion-gateway/tests/conf_sync_list_deadline.rs)
exercises a withheld initial body, a partial relist body, metadata progress,
route matching during recovery, and a multi-megabyte replacement on the same
channel. Recheck these boundaries if the RPC becomes streaming or the timeout
moves into shared transport middleware.

Verified on 2026-12-02 with the Gateway configuration test
`conf_sync_list_timeout_defaults_and_requires_a_positive_duration` and the
`conf_sync_list_deadline`, `conf_sync_failover`, and `conf_sync_payload_dispatch`
wire tests. All four passed.
