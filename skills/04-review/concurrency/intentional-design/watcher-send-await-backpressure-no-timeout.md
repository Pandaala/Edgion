---
name: watcher-send-await-backpressure-no-timeout
description: Review per-client conf_sync Watch backpressure, slow-reader retention and the accepted absence of send_timeout.
status: accepted-tradeoff
finding_id: sync-03
closed: 2026-06-14
knowledge_type: intentional-design
---

# Watcher `send(...).await` end-to-end backpressure (no `send_timeout`) — DESIGN-TRADEOFF

**Status:** ⚠️ accepted tradeoff · 2026-06-14
**Severity:** Low (control-plane convergence latency on a slow/stuck Gateway; not an availability or fairness defect)

## Conclusion

Each Gateway's Watch stream awaits every send through three capacity-one queues.
They carry the JSON batch, the batch with its server ID, and the gRPC response.
A slow Gateway consumes at its own pace. If its cursor falls behind the retained
history, `WATCH_ERR_TOO_OLD_VERSION` triggers a List when it resumes. HTTP/2
keepalive detects an unresponsive connection while allowing a live peer to
pause application reads indefinitely. See [Watch payload retention](../../cpu-memory/review-evidence/conf-sync-watcher-mpsc-chain-not-backlog.md).

Fix suggestions of the form "replace the unconditional `send(...).await` with `send_timeout`/
`try_send` + a drop policy: on a full downstream after a short deadline, record a
'events dropped for slow client' metric, close the watcher, and rely on the Gateway's reconnect
to relist (Envoy management-plane style)" are **not accepted** as a narrow review fix.

### Resource Watch teardown

Backpressure lasts while the subscriber, captured leadership term and Controller
process are live. Dropping the resource Watch response stream releases the
forwarder and its upstream receiver even on an idle kind. Term or process
cancellation also interrupts a pending gRPC enqueue, including a reload signal
or codec error. Frames already in the output queue can still drain before EOF.

Keep the lifecycle signals around the complete forwarding loop. A disconnect
check inside the event branch misses idle streams. A shutdown check alongside
the event branch cannot interrupt a send awaited inside that branch. The
[resource Watch tests](../../../../edgion-controller/tests/unit/conf_sync/conf_server/grpc_server_test.rs)
exercise both boundaries through the gRPC service by observing upstream receiver
closure before publishing another event or draining the full output queue.

### Scan-to-wait notification ordering

Accepted send backpressure does not permit an idle, up-to-date watcher to miss
the last update in the same generation. ARCH-087 prepares one `Notified` future
before reading EventStore and retains that exact future for the no-events wait.
Tokio's `notify_waiters()` observes future construction even before polling: an
earlier update is visible in the scan, and a later update is visible in the scan
or wakes the retained future. Broadcast, version recovery and reload polling are
unchanged; no send timeout or new lifecycle mechanism is introduced.

The cache regression publishes one event after the real empty scan returns and
before two retained futures are polled, then verifies both wake and the event is
available. Separate spawned-watcher coverage checks delivery and receiver-drop
cleanup. The boundary test does not inject a write inside the scan helper;
source review must also preserve future construction before the store read.

ARCH-119 applies the same construction-before-scan ordering to metadata counts.
`ClientRegistry::wait_for_change` returns the actual `Notified` synchronously;
constructing an async wrapper would not arm it. `watch_server_meta` compares the
scan against its last successfully enqueued count, including the initial RPC
snapshot, and rescans after each send. This closes missed latest-count projection
without changing the eight-entry metadata queue, awaited sends, or lifecycle
selection. Enqueue success is not a remote acknowledgement, and intermediate
membership states may coalesce.

## Core Rationale

**1. Watchers are already per-client isolated; a slow Gateway does not stall others.**

Each subscriber owns its send loop and queues. Subscribers can share the same
serialized batch, but the ring and batch-cache locks are released before an
async send. A pending send waits for that subscriber's receiver to make room.
Further broadcasts cannot cause it to rescan the ring until its send completes.

**2. Falling behind is auto-healed by the bounded EventStore + relist, equivalent to Envoy's
"force resync".**

`EventStore` is a circular queue (`store.rs`, default capacity 200/kind). When the producer is
stuck on `send().await`, new events overwrite the oldest slots and advance `expire_sync_version`.
The next time the watcher scans the ring it returns
`WATCH_ERR_TOO_OLD_VERSION` for `from_version < expire_sync_version`,
forcing the client to relist and realign. A Gateway is never told it is caught up while it is
behind, and it never receives a corrupt/partial view. This is functionally the same outcome as
Envoy's "drop the lagging client and make it re-sync" — Edgion just triggers the resync from
circular-buffer overflow rather than from an explicit send-buffer drop.

**3. Keepalive does not bound an application's stalled-read duration.**

A slow Gateway advances as it drains batches, then detects `TooOldVersion` if it
has fallen behind the ring. A peer can stop consuming application data while
still acknowledging HTTP/2 PINGs; such a Watch can remain blocked indefinitely.
The historical claim that every stuck reader is disconnected within 15 seconds
was incorrect. The accepted per-client backpressure policy is unchanged, but it
retains queued/in-flight data until consumption resumes or the subscription ends.

**4. The verification note itself walks back the worker-thread / fairness claims.**

The finding's own note concedes the "blocked send pins a Tokio worker thread" framing is
imprecise — an `.await` yields the task to the scheduler; a parked future is not an OS thread
and consumes negligible resources. The "degrades scheduling latency for healthy Gateways"
impact rests on that walked-back claim and does not hold.

## Fix Suggestions Not Accepted

- **"Replace `send(...).await` with `send_timeout`/`try_send` + drop + close-watcher + metric,
  forcing the Gateway to reconnect/relist"** — this is a behavior change, not a bug fix. It
  converts slow-but-alive Gateways that could keep up under backpressure into forced relists;
  a full List is heavier than incremental Watch and lands precisely when the control plane is
  already under load, adding pressure rather than relieving it. This accepts
  indefinite retention for a live peer that stops reading; the smaller payload
  queues reduce retention, but do not establish a process-wide byte bound.
- **"Use an unbounded per-client channel with a buffered-event cap, drop the client past the
  cap"** — same force-relist downside, plus it removes the end-to-end backpressure that today
  keeps a slow consumer from making the Controller buffer unboundedly. The bounded chain +
  circular-buffer overflow already provides the cap with a cheaper recovery (relist on
  `TooOldVersion`).
- **"Add per-client isolation so one slow Gateway cannot stall the management plane"** — the
  watchers are already per-client isolated (one task + one channel chain each); there is no
  shared event loop to stall (rationale #1).

## Re-evaluation Triggers

Re-open this decision only if:

- Large configuration payloads or stalled readers cause measured retained-memory
  pressure. Keepalive alone cannot dismiss this concern.

- Profiling on a real deployment shows a slow/stuck Gateway measurably degrading **other**
  Gateways' config-sync convergence (not just its own), proving a cross-client coupling this
  analysis missed.
- The watcher architecture changes so that a single shared task/loop services multiple clients
  (removing the per-client task isolation that rationale #1 relies on).
- The `TooOldVersion` → relist realignment path is shown broken, so a
  backed-up Gateway can silently serve stale config without ever being forced to relist.

## Reference Cases

- sync-03 (review-envoy finding, 2026-06-14) — "Slow Gateway stalls the Controller watcher task
  via bounded-channel backpressure"; closed here as accepted tradeoff.
- [../cpu-memory/cases/conf-sync-watcher-mpsc-chain-not-backlog.md](../../cpu-memory/review-evidence/conf-sync-watcher-mpsc-chain-not-backlog.md)
  — sibling decision on the same channel chain, from the memory-backlog angle (same
  backpressure + `TooOldVersion`-relist mechanism).
- [relist-backoff-on-server-switch-intentional.md](relist-backoff-on-server-switch-intentional.md)
  — sibling conf-sync accepted-tradeoff on the client-side relist path.
- `edgion-controller/src/conf_sync/cache_server/cache.rs` — per-client Watch send loop.
- `edgion-controller/src/conf_sync/cache_server/store.rs` — circular queue overflow +
  `WATCH_ERR_TOO_OLD_VERSION`.
- `edgion-controller/src/conf_sync/conf_server/grpc_server.rs:10-13` — HTTP/2 keepalive bounds.
