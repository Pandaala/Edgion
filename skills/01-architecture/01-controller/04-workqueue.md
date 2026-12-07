---
name: controller-workqueue
description: Workqueue internals — dedup, dirty requeue, delayed enqueue, TriggerChain cycle detection.
---

# Workqueue Mechanism

## Design

The Workqueue follows a Go controller-runtime style design. Each resource type owns its own queue instance, and provides:

- **Dedup**: the same key exists in the queue at most once
- **Dirty requeue**: re-enqueueing during processing is allowed; updates are not lost
- **Delayed enqueue**: coalesced scheduling for cross-resource requeue
- **TriggerChain**: cascade causality tracking and cycle detection

There is intentionally **no** exponential-backoff retry; a successful source relist provides another status reconciliation opportunity (see the note under WorkqueueConfig below).

Source file: `edgion-controller/src/conf_mgr/sync_runtime/workqueue.rs`

## Data Structures

### Workqueue Core Fields

Each kind owns two unbounded Tokio channels. The ready channel carries key
notifications to the worker. The delay task receives scheduled items on the
second channel and orders them in a min-heap by `ready_at`. Sending a
notification completes synchronously, including when the producer is the only
worker able to drain the ready channel.

One keyed table records ready and scheduled membership under a short lock. A key
in both stages occupies one table entry. Promotion, admission and removal update
membership before releasing the lock. Receiving, sleeping and running handlers
occur outside that lock.

### WorkItem

```rust
pub struct WorkItem {
    pub key: String,                // "namespace/name" (namespaced) or "name" (cluster-scoped)
    pub enqueue_time: Instant,      // enqueue time
    pub trigger_chain: TriggerChain, // cascade trace chain
}
```

`WorkItem::new(key)` creates an original event with an empty chain. Cross-resource
paths pass the chain through queue APIs; there is no `WorkItem::with_chain` constructor.

Only the `key` (a `String`) flows through the ready-queue channel. The `enqueue_time` and merged
`trigger_chain` live in the ready entry; `dequeue()` reconstructs the
`WorkItem` by pairing the dequeued key with its `PendingEntry`.

## WorkqueueConfig

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `default_requeue_delay` | `Duration` | 100ms | Default delay for cross-resource requeue |
| `max_trigger_cycles` | `usize` | 5 | Maximum number of times the same (kind, key) may appear in a trigger chain |
| `max_trigger_depth` | `usize` | 20 | Maximum total depth of a trigger chain (safety net) |

> **Note**: exponential-backoff retry (`requeue_with_backoff`) has been removed. Kubernetes source relists enqueue old and current keys, including unchanged objects, after committing a complete raw snapshot. The worker can retry a failed status write if the computed status still differs from raw persisted status. This recovery is source-scoped, has no time bound, and does not occur merely because WATCH reconnects without a new LIST. Relevant events and dependency/leadership requeues provide other opportunities. Accurately distinguishing transient and permanent failures at this layer remains outside the accepted retry policy.

## Dedup Mechanism

The two stages deduplicate independently:

- `enqueue()` checks only `pending`:

```text
enqueue("ns/my-route"):
  pending already contains "ns/my-route"?
    ├─ yes → skip, return false
    └─ no  → insert into pending → send to mpsc → return true
```

- `enqueue_after()` checks only `scheduled` (does not check `pending`):

```text
enqueue_after("ns/my-route", 100ms, chain):
  scheduled already contains "ns/my-route"?
    ├─ yes → skip, return false
    └─ no  → insert into scheduled → send to delay heap → return true
```

The same key can have both a ready entry and a scheduled notification. When
the delay expires, `ReadyQueue::publish` retains one ready entry with the
deeper trigger chain so cycle detection sees the cascade history.

If the worker consumes a ready notification before the delay expires, the later
promotion schedules a fresh reconciliation with its trigger chain.

## Dirty Requeue Pattern

Key design point: **no "processing" state is tracked**. A key is removed from `pending` immediately upon `dequeue()`, not when processing finishes.

```text
Timeline:
  t1: enqueue("ns/a")    → pending = {"ns/a"}
  t2: dequeue()           → pending = {}          // removed immediately
  t3: (during processing) enqueue("ns/a") → pending = {"ns/a"}  // re-enqueue allowed
  t4: done("ns/a")        → (no-op)
  t5: dequeue()           → pending = {}          // process the latest version
```

This guarantees that updates arriving during processing are not lost: even if a key is currently being processed, new changes can still be enqueued and processed afterwards.

The `done()` method is currently a no-op (only logs). It remains a lifecycle
hook used by the current queue interface, not a compatibility promise; remove
it if all current call sites and the trait no longer need the hook.

## Delayed Enqueue (enqueue_after)

Used for coalesced scheduling of cross-resource requeue. When a change to resource A needs to trigger reprocessing of resource B, delayed enqueue coalesces multiple triggers within a short time window:

```text
enqueue_after("ns/gateway-1", 100ms, chain):
  scheduled already contains "ns/gateway-1"?
    ├─ yes → skip (scheduled-level dedup)
    └─ no  → insert into scheduled → send DelayedItem to delay_tx
```

A background delay-loop task manages a `BinaryHeap<DelayedItem>` (min-heap ordered by `ready_at`):

```text
loop {
    if heap is empty → block waiting on delay_rx.recv()
    else {
        tokio::select! {
            sleep(next due time) => {
                pop all due items → check pending dedup → send to ready queue
            }
            delay_rx.recv() => {
                push the new delayed item into the heap
            }
        }
    }
}
```

Once a delayed item is due, it is removed from `scheduled`. A new key is inserted
into `pending` and sent to the ready queue; an existing key keeps one ready item
but merges the deeper TriggerChain into its `PendingEntry`.

## TriggerChain — Cascade Causality Tracking

TriggerChain is similar to HTTP's `X-Forwarded-For`; it records the resource path that caused a cascading requeue:

```rust
pub struct TriggerChain {
    pub sources: SmallVec<[TriggerSource; 4]>,  // stack-optimized; ≤4 hops have no heap allocation
}

pub struct TriggerSource {
    pub kind: &'static str,   // e.g. "HTTPRoute", "Gateway"
    pub key: String,           // e.g. "default/my-route"
}
```

### Building the Chain

After each ResourceProcessor finishes processing, before requeueing downstream resources it calls `chain.extend(kind, key)` to append its own info:

```text
Original event: Secret/default/tls-cert changed
  → triggers requeue of Gateway/default/gw-1, chain = [Secret/default/tls-cert]
    → triggers requeue of HTTPRoute/default/route-1, chain = [Secret/default/tls-cert → Gateway/default/gw-1]
```

### Cycle Detection

Before enqueue, `would_exceed_cycle_limit()` checks how many times the target (kind, key) appears in the chain:

```text
chain.occurrence_count(target_kind, target_key) >= max_trigger_cycles?
  ├─ yes → terminate the cascade, do not enqueue
  └─ no  → enqueue normally
```

`max_trigger_cycles` defaults to 5, `max_trigger_depth` defaults to 20 (total-depth safety net).

Example: if `HTTPRoute/default/route-1` has already appeared 5 times in the chain, the next attempt to requeue this resource is blocked, preventing an infinite loop.

## Worker Lifecycle

A worker is the async task that consumes the Workqueue. Each `ResourceController` has one worker:

```text
ResourceController event loop:
  Event::Applied(obj) → processor.process_init_item() (init phase)
  Event::InitDone     → processor.on_init_done()
                        worker_handle = spawn_worker(processor, ...)  // the worker is started here
  Event::Applied(obj) → processor.process_work_item() (runtime phase, driven by the worker)
```

**The worker starts only after `InitDone`**. During the init phase (LIST replay), events are processed synchronously by the event loop; once `InitDone` marks the LIST complete, the worker is spawned and starts consuming the Workqueue, processing incremental events asynchronously.

This design ensures that:

- During the init phase, the full data set is processed in order without intermediate states caused by concurrency
- During the runtime phase, the Workqueue decouples event reception from processing, supporting dedup and delayed (coalesced) requeue

## Backlog monitoring

`len()` and `is_empty()` refer to the ready queue. `backlog()` counts distinct
keys in either stage, including far-future scheduled items. A key being processed
counts only if new work for that key is queued. Each map bucket reserves space
for the optional ready entry, including its inline trigger-chain storage.
Draining work releases key and chain payloads, while the key map and delay
heap retain capacity for reuse after a burst.

Prometheus samples the backlog even during bootstrap. The default warning
requires more than 1000 keys of one kind on a ready FileSystem controller or elected ready leader for two continuous
minutes of evaluation. The threshold has no effect on admission. See the
[metrics inventory](../../../docs/en/ops-guide/observability/metrics-inventory.md).

## Key Source Files

| File | Responsibility |
|------|----------------|
| `edgion-controller/src/conf_mgr/sync_runtime/workqueue.rs` | Full Workqueue implementation |
| `edgion-controller/src/conf_mgr/sync_runtime/resource_processor/processor.rs` | ResourceProcessor; uses Workqueue |
| `edgion-controller/src/conf_mgr/conf_center/kubernetes/resource_controller.rs` | K8s ResourceController, spawn_worker |
| `edgion-controller/src/conf_mgr/conf_center/file_system/resource_controller.rs` | File-system ResourceController, spawn_worker |
| `edgion-controller/src/conf_mgr/conf_center/etcd/resource_controller.rs` | Etcd ResourceController, spawn_worker |

Stage diagnostics sample ready and scheduled membership under the queue state lock. Each stage counts its own waiting keys. The alert uses the distinct-key union.
