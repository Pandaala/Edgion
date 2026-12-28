---
name: event-store-version-retention
description: Review Controller sync version allocation, deleted key retention and Watch ordering.
knowledge_type: regression-guards
---

# Controller event versions and deleted keys

## Conclusion and scope

The Controller assigns versions while mutating the per-kind store under its
write lock. Keep the current resources and bounded Watch history. A deleted
key needs no separate version record after its event leaves that history.
See [write ordering](../../../01-architecture/01-controller/07-cache-server.md#write-ordering).

## Rationale and evidence

`ctrl-center-07` found that `EventStore::apply_event` inserted a
`last_version_by_key` entry even for Delete. Ring eviction released the event
but left the key in that map until reset or teardown. A long-lived Controller
accumulated names even when its live EndpointSlice count returned to zero.

`ResourceProcessor` already used automatic allocation. Removing the optional
version from `save`, `remove` and `CacheEventDispatch::apply_change` also closes
the preassignment path used by fixtures. [ServerCache](../../../../edgion-controller/src/conf_sync/cache_server/cache.rs)
locks before [EventStore](../../../../edgion-controller/src/conf_sync/cache_server/store.rs)
allocates the version for initialization or a runtime event. The store returns
the assigned value for logging. Runtime writes append before notifying readers.

## Alternatives and limits

Never discard a delete because a different key received a higher version during
cleanup. The per-kind worker reconciles source state. The sync counter orders
publication and cannot establish freshness of an external resource. Other
writers can create gaps between two events in a ring. Watch expiry still
depends on the last evicted version. See [ring retention](../intentional-design/ring-buffer-fixed-capacity-toooldversion-relist.md).

## Verification and re-evaluation

An isolated run of the old and new stores added and deleted 100,000 distinct
EndpointSlices with a 200-event ring. Both finished with zero live keys and
200 events. The old map still held 100,000 entries. The new store has no such
index. This establishes key retention for this workload, not a process memory cap.

The Controller cache tests cover delayed cross-key deletes, same-key writes,
recreation after eviction, cursor gaps, concurrent publication and Watch batch
invalidation. The real gRPC `conf_sync_payload` test passed with the List
cursor and actual event versions. Reassess if a writer can reserve versions
before acquiring the lock, replay externally numbered events, or bypass the
serial source worker.

## Resolution references

- `ctrl-center-07` (P3, fixed) — [resource churn and Watch boundaries](../../../../edgion-controller/tests/unit/conf_sync/cache_server/store_test.rs)
  and [concurrent writes](../../../../edgion-controller/tests/unit/conf_sync/cache_server/cache_test.rs).
