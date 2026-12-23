---
name: local-connection-admission-transitions
description: Review local connection token-bucket concurrency, persistent entry binding, and lazy runtime-generation activation.
knowledge_type: regression-guards
---

# Local connection admission and configuration transitions

## Conclusion and scope

D0100 identified lost token decrements and incoherent configuration updates in
the Gateway's local `ConnectionRateLimit` budget. The correction makes each
entry/port admission one locked transition: initialize if necessary, settle
elapsed refill, adopt a newer configuration, adjust capacity, and consume.

The canonical authorities are the atomic shared-state and coherent-publication
rules in [the design index](../../../00-design-rules.md), together with the
existing [entry identity and lifetime rule](connection-rate-limit-entry-scoped-buckets.md).
The user approved per-port first-use activation and its old-runtime behavior
before implementation. This is not a requirement for every future limiter to
use a mutex, nor a cross-process transaction guarantee.

## Rationale and evidence

The previous `local_gate.rs::refill` locked refill only, loaded a balance, and
later stored a replenished value. A concurrent successful consumption CAS could
be overwritten. `update_params` separately wrote rate, interval and balance and
could also overwrite consumption. Every connection acquired the process-global
registry mutex and reapplied the calling runtime's parameters, allowing old and
new runtimes to alternate capacity credits.

`connection_rate_limit/local_gate.rs` now owns:

- `LocalGateRegistry`: the same process-lifetime budget registry. Construction
  binds an entry once; no connection hit looks up a scope in the global map.
- `LocalGateBinding`: immutable entry handle, checked generation and local
  rate/interval for a compiled runtime. Reservation alone never changes a bucket.
- `EntryGates`: one sparse `u16` port map per entry. Hits clone the bucket Arc
  under a read lock and drop it before taking the bucket mutex. Misses recheck
  under a write lock and publish a single unactivated bucket.
- `LocalRateGate.state`: `Mutex<PortState>`. The first locked admission
  chooses the initial configuration, even if another generation created the slot.
- `GateState`: active generation, parameters, `u128` milli-token balance and
  monotonic refill timestamp. Zero is a valid initialized timestamp. The local
  arithmetic proof and measured cost are in the
  [algorithm contract](../../../12-algorithms/local-connection-token-bucket.md).

`ConnectionRateLimitPlugin::new` reserves only for valid local configurations;
reservation exhaustion uses existing invalid-init denial. `on_connection` consumes
through the bound entry and releases all gate locks before metrics, denial-string
construction, or Redis calls. Existing policy Block/Bypass/disabled handling and
the runtime's front fail-closed gate remain authoritative.

### Local per-source admission

For `gw-plugrt-05` / `local-per-source-ip-connection-rate-limit`, the old
`needs_redis()` always required a Redis reference for `perSourceIp` and
the runtime had only a listener bucket. Now `PerSourceIpMode::Redis`
preserves the default. `Local` requires no source Redis reference or call.
`LocalAndRedis` applies both limits, so Redis failure with Allow cannot
override local denial. A distributed listener independently needs Redis.
The active reference owner check uses the same predicate as validation.

The runtime resolves the selected address once and folds mapped IPv4.
Only TCPRoute supplies a trusted effective `RemoteIp`. Missing identity
denies before local consumption. Both local checks must succeed to debit
either dimension. A source denial retains the listener's unrounded elapsed
time unless new parameters require settlement. Repeated retries would
otherwise discard fractions of the listener's refill. A local denial skips
both Redis checks in that entry. Keep
UDP admission on session creation only. HTTP fixed windows and overflow
semantics remain separate.

The existing port state owns at most 4,096 source buckets and the same
number of refill deadlines. Ports retain their latest source policy.
Each IP settles its own previous rate on next use before adopting that
policy. Only full buckets can be replaced, including after configuration
changes. Saturation can reject legitimate unseen IPs until a balance refills.
See the [deadline proof](../../../12-algorithms/local-connection-token-bucket.md#local-ip-accounting).
A per-port bound does not cap the number of configured entry identities.

### Generation boundary

Each `CacheData` writer orders only its own resource kind. A route update can
create the first demand for an existing stream plugin. Across kinds,
`PluginPublisher::commit` holds the publisher's writer lock through composition,
on-demand `StreamPluginGeneration::compile` and publication of the snapshot.
This order does not cover independent callers publishing runtimes in reverse.

A port adopts a higher generation only when that generation reaches admission.
It first refills using its old parameters, then adds only a capacity increase or
clamps on a decrease. A changed interval starts at the effective current sample;
unchanged parameters retain any uncredited elapsed fraction. Denial still commits
a valid generation change. Older invocations cannot restore older parameters.

Ports advance independently; unused intermediate generations do not create budget
events. Unpublished or front-gate-blocked runtime construction is inert. Removing
or disabling an entry does not evict it; a resumed identical identity retains its
budget and accrues idle refill at the last activated rate. Generation reservation
never wraps and does not use the refill timestamp as a generation marker.

## Alternatives and limits

- Pinned invocations keep their own enabled dimensions, IP selector and
  Redis checks. Only the local dimensions they execute use newer activated
  parameters. Local and Redis admission are sequential
  budgets, not an atomic policy migration. No local refund follows Redis denial.
- The [layered-attachment rule](connection-rate-limit-layered-attachments.md)
  still applies, including two consumptions for the identical listener/TCP reference.
  `DirectPeerIp`, Redis order, timeout and failure-policy defaults are unchanged.
- The [D0099 scheduling tradeoff](../../listeners/intentional-design/bounded-serial-connection-admission.md)
  remains separate; this fix does not isolate Redis waits from Pingora accept tasks.
- The local `u128` representation avoids overflowing scaled balance/refill. Its
  construction boundary also enforces the shared configuration/Lua/Redis numeric
  domain owned by `edgion-resources/src/redis_rate_limit.rs`.
- This is the existing no-eviction registry's representation replacement, not a
  new parallel store or third generic cache. Entry count can grow with operator
  churn; a `u16` port bound does not bound total process memory.
- Per-entry read-lock contention remains possible. The algorithm page records
  regressions in several single-worker microbenchmark cases; neither the
  correction nor the independent review claims uniform performance improvement.

## Verification and re-evaluation

Local source verification for `gw-plugrt-05` on 2026-12-23:

- Targeted resource and Controller tests covered mode defaults, validation,
  reference ownership and status. Both CRD coverage suites passed (33 + 8).
- Gateway stream and HTTP local rate-limit filters passed 149 tests with one
  ignored measurement. Tests include full-table churn, concurrent
  admissions, mapped address identity, pinned dimensions and IP selectors,
  stale generations and fractional
  listener refill under repeated source denials.
- Local Gateway, TCPRoute and UDPRoute StreamPlugins suites passed 6, 8 and 4
  cases respectively. `TcpEspReload` exhausted one admission, raised the rate
  from one to two and admitted exactly one more before restoring the ACL.
  On a single Gateway, immediate repetition previously failed when the
  initial echo reached a depleted bucket. After limiting retries to that
  initial echo, three consecutive Gateway runs passed. Both repeated UDP
  runs passed with a local rejection counter increase and continued echo
  on the established session. An echo from the second UDP socket still fails the test because
  the aggregate counter cannot distinguish port reuse from excess admission.
  Cache residue checks passed for registered stores. They do not assert
  release of local budgets. The IP indices are private state of the existing
  process-lifetime port budget. Fixed-clock churn tests check their size
  and deadline consistency. Kubernetes fixtures were reviewed only.
- A separate local Redis 7.4.7 pause experiment exercised both failure
  policies in `LocalAndRedis` with a 100 ms timeout. The first attempt
  followed the Redis failure policy. An immediate retry was denied locally.
  Each pair added one Redis runtime failure and one local source rejection.
- Independent reviews, workspace all-target check and Clippy, formatting
  and repository guards passed. No full workspace test run was requested.

Historical listener-only verification on 2026-09-10:

- `cargo test -p edgion-gateway --lib plugins::stream --locked`: 83 passed,
  one measurement test ignored.
- `cargo test -p edgion-gateway --lib rate_limit --locked`: 91 passed,
  one measurement test ignored. These filters overlap; counts are not additive.
- The isolated optimized local-state harness using `parking_lot 0.12.5` passed
  20 tests. The explicitly run contention fixture is recorded in the algorithm page.
- `cargo fmt --all`, workspace all-target check and Clippy passed. Clippy emitted
  existing repository warnings, including the unchanged plugin interval clamp.
- Agent-document, SSA-force, metrics-inventory, Pingora-source and Gateway tracing
  guards passed. SHA-256 verification found all 3,361 frozen integration files unchanged.
- Independent full code/knowledge review and a follow-up review of the final
  `parking_lot` correction returned LGTM. No full workspace test suite or live
  cross-process integration run was performed for this correction.

Tests exercise fixed-time exact capacity, controlled refill/consumption overlap,
concurrent first use, once-only expansion, shrink/interval races, stale/skipped/
equal generations, zero/reversed samples, full local integer representation,
generation exhaustion, isolation and retained identity. Runtime/store/bridge tests
execute admissions across full/delta updates, delete/recreate, disabled/invalid/
policy states and layered attachments, rather than only checking pointer identity.

Re-evaluate if cross-kind compilation and publication no longer share the writer lock, activation must
occur at publication rather than first use, reclamation changes, numeric or
rounding semantics change, or measured port-map contention matters to the target
deployment. Deterministic Gateway tests do not replace a cross-process hot-reload
traffic test; the original D0100 verification excluded live integration changes.

## Resolution references

- `D0100` / `make-local-rate-gate-transitions-linearizable`: confirmed local
  correctness defect; user-approved design implemented and verified.
- `gw-plugin-acl-rl-04-stream`: earlier identity correction, not evidence that
  concurrent admission or generation changes were already correct.
