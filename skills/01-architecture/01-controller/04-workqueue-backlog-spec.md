# Controller workqueue progress and backlog alert specification

## Problem

A resource worker can schedule another key of its own kind while reconciling.
At the former capacity of 5000 messages, that worker could wait for the delay
receiver while the delay task waited for the same worker to drain the ready
receiver. A quiet cluster could remain stuck after the original burst ended.

## Queue contract

Use one serial worker per kind. Immediate enqueue, delayed scheduling and
promotion send notifications synchronously through unbounded Tokio channels.
Under a short per-queue lock, track each distinct key with a ready entry
(enqueue time and trigger chain) and a scheduled flag. Each stage admits at
most one outstanding notification per key. Promotion atomically clears the
scheduled flag and creates a ready entry or merges the deeper chain into the
existing entry. Dequeue clears ready membership before processing. Retain a
key until both stages have released it. A failed send rolls back only its own
stage. Keep locks out of timer waits, receive waits and reconciliation.
Charge Tokio's cooperative task budget before admission and before each
due-item promotion. A batch can then yield to other tasks or epoch cancellation
without suspending a partially published notification.

Live payloads depend on the distinct outstanding keys and their trigger chains.
Each occupied hash bucket reserves space for a ready entry even when the key
is only scheduled. The key map and delay heap retain their allocated capacity
after a burst, including when backlog reaches zero. No configured
threshold drops keys, blocks producers or evicts work. The threshold belongs
to the alert rule. Keep existing trigger-depth and cycle limits.

## Observation and alerting

Expose the distinct queued-key count by resource kind from the live processor
registry on every scrape, including during initial LIST. A key in both stages
counts once. Processing alone contributes zero. Sample current Controller
readiness separately so initialization can be observed without paging.

The default warning requires the same scrape target to be ready (and elected leader for Kubernetes and etcd) and
above 1000 queued keys of one kind continuously for two minutes. Standby or
initializing targets cannot start the pending interval. This also covers
all-serve leadership acquisition with already warm caches. Keep both shipped
Prometheus rule formats in sync. The pending interval uses observed samples;
a leadership change entirely between scrapes is invisible to this rule.
Emit no queue high-water or recovery logs.

## Acceptance

- Queue more than the old capacity with no consumer, schedule same-kind work
  and drain every distinct ready key. Verify collisions, dirty requeue, chain
  merging and cleanup.
- Verify backlog across scheduling, overlap, promotion, dequeue and processor
  replacement. Retain source-relist convergence and cancellation coverage.
- Check the threshold boundary, transient spikes, long initialization,
  leadership and the two-minute pending interval.
- Run focused Controller tests, workspace formatting, compilation, lint and
  repository guards before closing the finding.

Stage diagnostics sample ready and scheduled membership under the queue state lock. Each stage counts its own waiting keys. The alert uses the distinct-key union.
