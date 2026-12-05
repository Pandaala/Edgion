# ResponseCache process memory budget

## Configuration and ownership

Each Gateway process owns one cache shared by the logical Gateways and routes it
serves. Configure its restart-time byte ceiling with `response_cache.total_bytes`
(128 MiB by default, 2147483648 for 2 GiB). Budget is acquired on demand.
Require at least 16 MiB and a representable addressable size. Reject invalid
configuration at startup. The only operator capacity setting is this ceiling.
The HTTPRoute attachment, admission, key, TTL, clean transport completion and
publication generation contracts remain those of [public GET sharing](response-cache-public-get.md).

## Charges and admission

Use the process ledger to reserve before allocating and release after the last
owner drops. Charge backing capacity of body and serialized metadata, fixed
infrastructure, control/index overhead, reader pins, scratch and pending owners.
These are cache-owned byte charges with conservative control allowances. RSS
also includes allocator overhead, fragmentation and unrelated process memory.
Use checked arithmetic. Refused admission, cancellation and failed fallible buffer reservations
release reservations and allow the origin response to continue.

Keep the 1 MiB object body limit and 16 KiB metadata limit. Reserve the exact
serialized metadata size. With a single valid Content-Length, reserve that many
body bytes and require an exact match at EOS. Ambiguous or oversized lengths
bypass capture. Without a declared length, reserve the body cap. Neither path
allocates during chunk callbacks. Discard already expired fills before compaction
and recheck freshness before insertion under the index lock. For a short body in
an oversized buffer, charge both allocations before copying, free the original
and then release its charge. Reuse an exact capacity buffer directly. Keep
copies outside the index lock. Concurrent fills including transient copies can use at
most one quarter of the configured total. Limit visible entry charges to three
quarters, leaving space during ordinary full-cache operation for hits and fills.
The global ledger is authoritative even with detached readers and old epochs.

## Eviction and visibility

Use one on-demand index with process-wide least-recently-used ordering. A hit
promotes its entry. Publishing a completed object evicts least-recent entries
until the visible byte target allows insertion. Include a nonzero conservative
index/control charge per entry so small or empty objects are bounded. Account
for transient tree growth. The index owns the allowance for a B-tree path that
can remain allocated while values drop during destruction. Retire its tree and
allowance together. Install the new publication and release the publisher lock
before destroying the detached tree. Requests holding an old publication retain
only its epoch control charge once that tree has been destroyed.
Recheck node sizes, branching and destruction order on Rust toolchain changes.
Avoid eager slot arrays, whole-index traversal on requests, and work proportional to the process
budget for one insertion. Inspect at most 32 candidates per insertion, before
changing the index. Bypass a fill if it cannot fit within that work.
Failed concurrent-fill admission preserves visible entries. Removing an entry from the index releases visibility
immediately; an outstanding reader retains the object's charge until drop.
Full and incremental Gateway publications reuse the active process epoch when their
traffic inputs are equal. Attached-route counts, operational labels and annotations,
and certificate Secret bookkeeping can change while the Gateway view advances.
A delete followed by recreation in the same watch batch starts a new lifetime,
including for local Gateways without a UID. A different resolved upstream identity,
listener admission or other Gateway traffic input retires the epoch.
HTTPRoute publication uses the shared cache key to isolate requests for
changed rules and origins while preserving unrelated cached responses.
A late fill under the former key must remain invisible to requests matching
the changed rule. Replaying an identical EdgionPlugins source preserves the
active cache, whereas a fresh add starts a new plugin lifetime.
Replacement, conditional removal of corrupt/expired entries and epoch retirement
preserve identity and ordering under concurrency. Expired entries never replay.

The algorithm belongs in `edgion-algo::cache`. Its existing count-based LRU
initializes the entire slot array up front; TinyUFO lacks exact removal and
strict replacement. The budgeted store needs on-demand nodes and explicit
least-recent removal with the Gateway maintaining the ownership ledger.

## Acceptance

- Accept the 2 GiB example without allocating a proportional index at startup.
- Retain and hit at least 256 distinct small responses under the default
  budget through the real Gateway and origin. A second pass adds no upstream attempts.
- With a deliberately small test budget verify byte-driven LRU eviction, hit
  promotion, bounded eviction work, exact replacement accounting and reader
  pinning. Verify concurrent admissions and failures never exceed the ceiling.
- Verify allocation-free chunk capture, peak accounting through compaction,
  failed/cancelled fill cleanup, epoch fencing, and zero residue after removal.
  Keep the existing static and dynamic integration suites.

Concurrent cold and expired misses can share a fill within the current process
and epoch. Admit at most 32 followers per fill under the process budget. Each
follower waits once for up to 250 ms, subject to its own request deadline.
Completion permits a fresh lookup through the existing hit path. Wake followers
when capture fails or the epoch retires. Never hold the index lock while waiting.
The in-flight B-tree takes its own destruction-path allowance while nonempty.
The tree, per-fill control, and follower reservations use the pending ledger.
Retiring the epoch detaches both trees under the index lock, then wakes the
retired followers before reclaiming the response entries.
