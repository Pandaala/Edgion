---
name: conf-sync-compress-event-vec-per-key
description: Use when reviewing findings that the conf_sync CompressEvent per-key Vec<ResourceChange> is unbounded / causes OOM / degrades to an O(N) scan; confirmed-real but won't-fix design tradeoff.
knowledge_type: intentional-design
---

> See also: [cpu-memory/SKILL.md](../SKILL.md) for the index.

# conf_sync `CompressEvent` Per-Key `Vec<ResourceChange>` — DESIGN-TRADEOFF (won't-fix)

## Conclusion

`CompressEvent.events: HashMap<String, Vec<ResourceChange>>` (`edgion-gateway/src/conf_sync/cache_client/cache_data.rs`) accumulates one `Vec` element per event for a key inside the 100ms `BATCH_DEBOUNCE` window. A present key is classified with one `any()` scan. An add qualifies for every kind. An observed delete also qualifies for Service, EndpointSlice and EdgionGatewayConfig, so recreation retires prior discovery state or cipher history. The per-key storage and scan cost are `O(event_count)` on the configuration path.

The original proposal to replace the history with a flag was closed won't-fix on 2026-05-21. Any future compact representation must also preserve the observed deletions used by these handlers.

## Core Rationale

**1. The "unbounded memory / OOM" framing is inaccurate.**

`ResourceChange` is a 6-variant `Copy` enum that fits in 1 byte (`edgion-common/src/conf_sync/traits.rs:5-19`). Even 1000 events on a single key is ~1 KB plus one `Vec` heap allocation — negligible. The `HashMap` key count is bounded by the number of distinct resource names, which is governed by the controller's event batch size. There is no realistic OOM surface.

**2. It is a control-plane path, not the request hot path.**

`add_event` is reached only from `apply_change` / the watch-stream loop (`event_dispatch.rs`), i.e. config sync on relist / watch events / rolling updates. The `any()` scan runs once per debounce window (`BATCH_DEBOUNCE = 100ms`) inside `process_compressed_events`, never per request. The real cost is a few wasted allocations + a short scan on an event-level path; it does not affect data-plane latency.

**3. A storage change needs measured benefit and equivalent lifecycle handling.**

The original review found no measured benefit from replacing the scan with a flag. Discovery now needs to distinguish a plain update from a delete followed by a runtime update. The project's standing rule is to defer storage optimizations until profiling proves a bottleneck (see [performance-review-methodology.md](../review-evidence/performance-review-methodology.md)).

## Fix Suggestions Not Accepted

- "Collapse the per-key `Vec` to `has_add: bool`" — the original flag alone would lose the discovery recreation signal.
- "Add a capacity cap / `with_capacity` to the per-key `Vec`" — caps a non-problem; the Vec is already bounded by the per-key event count within one 100ms window and the data is 1 byte/event.
- "Switch to a different container to avoid the O(N) scan" — same as above; the scan is on the debounced control-plane path, not measured as a hotspot.

## Re-evaluation Triggers

Re-open this decision only if:

- Profiling shows the `any()` scan or the per-event `Vec` allocation in `process_compressed_events` / `add_event` as a measurable hotspot on the conf-sync apply path.
- Per-key event volume within one debounce window grows far beyond the controller batch size, making the per-key `Vec` non-trivial memory.
- Classification requires event ordering beyond the current per-kind presence checks.

## Reference Cases

- F-012 (`tasks/issues/conf-sync-F012-event-compression-unbounded-vec.md`), Round B verdict: confirmed, OOM overstated, severity → Low; closed won't-fix 2026-05-21.
- Source: `edgion-gateway/src/conf_sync/cache_client/cache_data.rs` (`CompressEvent`, `add_event`, `process_compressed_events`).
- Enum size: `edgion-common/src/conf_sync/traits.rs:5-19` (`ResourceChange` 1-byte `Copy`).
- Methodology: [cpu-memory/performance-review-methodology.md](../review-evidence/performance-review-methodology.md).
