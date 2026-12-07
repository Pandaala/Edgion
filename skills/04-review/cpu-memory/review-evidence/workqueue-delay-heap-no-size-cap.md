---
name: workqueue-delay-heap-no-size-cap
description: Use when reviewing Controller delay-heap retention and per-key deduplication.
knowledge_type: review-evidence
---

# Workqueue delay-heap retention

`Workqueue::enqueue_after` admits one outstanding delayed item per kind and
key. A duplicate returns before sending a notification. Due-item promotion
clears scheduled membership and merges the deeper trigger chain when the key
already has a ready entry. Repeated scheduling of the same key therefore
cannot grow the delay heap in proportion to the number of calls.

Distinct outstanding keys, their lengths and retained trigger chains determine
the live payload. Even a delayed-only key occupies a map bucket with space for
the inline ready entry. The map and heap keep their backing allocations after
drain, so a zero backlog can coexist with capacity retained from a past peak.
Pending deletes and dependency requeues can name keys absent from
the current store, so store size is not an upper bound. Cycle and depth limits
bound individual trigger chains, while a large fan-out can still schedule many
distinct keys. Revisit retention if a key can occupy multiple scheduled slots
or heap profiles show retained capacity causing material memory pressure.

The original review cited channel capacity as protection. The subsequent
[producer-progress correction](../../controller/regression-guards/workqueue-producer-progress.md)
removed that capacity. Backlog alerting tracks distinct outstanding keys, and
the alert threshold does not evict delayed work.
