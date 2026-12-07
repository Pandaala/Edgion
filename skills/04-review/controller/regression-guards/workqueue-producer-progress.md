---
name: workqueue-producer-progress
description: Use when reviewing per-kind queue admission, delayed promotion and backlog monitoring.
knowledge_type: regression-guards
---

# Workqueue producers can enqueue while their own worker is busy

`ctrl-proc-04` identified a progress failure in the Controller. The
[HTTPRoute delegation handler](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/http_route.rs)
can call `HandlerContext::requeue` for its own kind. Formerly the
worker could block sending that key to a full delay channel while the delay
task was blocked promoting another key to the full ready channel. Only the
blocked worker could free a ready slot.

The [workqueue contract](../../../01-architecture/01-controller/04-workqueue.md)
requires one serial worker per kind. Both notification sends now complete
without waiting for consumer capacity, including inside bootstrap hooks
before the worker starts. Deduplicate each stage independently. Atomically
promote delayed membership and merge the deeper trigger chain into an
existing ready entry. Clear ready membership at dequeue to allow dirty
requeue while a handler is running.

Bulk admission and due-item promotion charge Tokio's cooperative budget before
mutating queue state. The large-relist cancellation test observes a poll that
published only part of a relist and cancels the epoch before the next poll.
Its forced-abort case verifies full delivery with a blocked consumer.

Count the union of ready and scheduled keys for operational backlog. A
ready-only count hides delays, while adding the two stage depths counts
overlapping keys twice. The default warning requires a ready FileSystem controller or elected ready leader and more
than 1000 distinct keys of one kind for two minutes of Prometheus evaluations.
Sampling continues during startup. Slow handlers and apiserver status writes
can still delay convergence, including when the queue stays below the
threshold.

The Kubernetes test
`bootstrap_with_a_large_same_kind_delayed_requeue_completes_and_drains`
seeds 5000 ready keys and schedules 12000 further keys during bootstrap. It
requires initialization to complete once and backlog to drain. The companion
large-relist tests exercise source convergence and shutdown with a blocked
worker. At verification, all 15 tests passed under
`cargo test -p edgion-controller --lib conf_mgr::conf_center::kubernetes::resource_controller::tests`.
Re-evaluate if queue admission, stage membership, worker ownership or the
readiness gate changes.

Stage diagnostics sample ready and scheduled membership under the queue state lock. Each stage counts its own waiting keys. The alert uses the distinct-key union.
