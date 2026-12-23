---
name: l4-rebuild-helper-clear-pass
description: Use when reviewing TCP / TLS / UDP `Global*RouteManagers` `rebuild_all_listener_managers` or `rebuild_affected_listener_managers` changes — the per-listener rebuild orchestration lives in one place (`routes/l4_rebuild.rs`), the clear-pass for active-but-no-routes listeners is required, and the gRPC / HTTP exclusion is deliberate.
knowledge_type: regression-guards
---

# L4 Rebuild Orchestration — Centralized in `l4_rebuild.rs`

**Audit date**: 2026-05-28
**Linked issue**: `path-norm-nonhttp-routes` F-007 (closed by extracting the
shared helper *and* baking in the missing clear-pass).

## Conclusion

All TCP / TLS / UDP `Global*RouteManagers::rebuild_all_listener_managers` and
`rebuild_affected_listener_managers` orchestration now flows through two
helpers:

- `pub(crate) fn rebuild_all_l4_listener_managers<R, M>(...)`
- `pub(crate) fn rebuild_affected_l4_listener_managers<R, M>(...)`

in `edgion-gateway/src/routes/l4_rebuild.rs`. The per-family `routes_mgr.rs`
methods take one listener inventory snapshot and
delegate, passing closures for `resolved_listeners_for_route`,
`get_or_create_listener_manager`, and `manager.rebuild`.

This sits alongside the sibling `apply_l4_partial_update` (in
`l4_partial_update.rs`) which already shared TCP/TLS/UDP `partial_update`
orchestration with the same `&'static str` log-tag + closure callback
convention.

## Required invariants — do not remove

1. **PGIS pre-create**: per-listener managers are created for every active
   listener (whether or not that listener currently has routes), so the
   listener-builder code always finds a stable `Arc<M>` to attach.

2. **Stale-sweep before clear-pass**: in `rebuild_all_l4_listener_managers`,
   the stale-sweep (drop `by_listener` entries with no routes AND not active
   in PGIS) **must** run before the clear-pass loop. Otherwise the clear-pass
   would emit a redundant empty snapshot on entries that are about to be
   removed.

3. **Clear-pass for active-but-no-routes** (the F-007 fix): after stale-sweep,
   walk `by_listener` once more and call `rebuild_one(entry, &empty_map)` on
   every entry whose key is **not** in `listener_buckets`. Without this pass
   a listener that previously held routes but has none after the rebuild
   keeps its old `ArcSwap<*RouteTable>` snapshot, and the data plane keeps
   forwarding to deleted backends. Removing the clear-pass to "save a pass"
   reintroduces F-007.

4. **PGIS access stays in wrappers, not in the helper**: each wrapper fetches
   its family-specific manager keys once and passes it in as
   `active_listener_keys: Vec<ListenerKey>`. This is the seam that lets unit
   tests inject a synthetic active set without mutating the global
   `ListenerGatewayInfoStore` singleton (see the regression tests
   `test_rebuild_all_clears_active_listener_with_no_routes` in
   `tcp|tls|udp/routes_mgr.rs`). Inlining PGIS back into the helper would
   silently break test isolation.

5. **Removed managers are cleared before their last local `Arc` is dropped**:
   listener proxies retain their own `Arc<M>`, so deleting the registry entry
   alone does not retire the route table. Both the full-rebuild stale sweep and
   the partial-update orphan sweep must use the `Arc` returned by
   `by_listener.remove`, publish the empty table through `rebuild_one`, and only
   then drop it. The partial rebuild collects referenced keys while bucketing routes and
   retires empty inactive managers in its orphan sweep. TCP tests exercise the
   generic L4 helper with a genuinely non-empty retained handle; HTTP and gRPC
   have matching family-specific tests.

For `gw-core3-01` follow-up `01-retain-bound-route-managers`, removing the
last route during PROXY policy isolation must publish an empty table to the
original TCP or TLS manager. Each family retains an existing manager only for
isolated keys of its own protocol. Restoring the original policy and adding a route must
update that same handle. The extra keys confer no routing eligibility and do
not pre-create a manager for a skipped socket. Frozen-only overlap keys with
no current declaration do not qualify. Gateway publication compares both
eligible and isolated key sets so deleting an already isolated declaration
still triggers reclamation. The policy lifecycle TCP wire case passed: new
connections through the original port reached the replacement backend, identified
by its echo response, after the last route was withdrawn and trust restored.
The route-manager unit suite passed, including termination and passthrough SNI
selection through the original TLS manager after full and incremental rebuilds.

The same retention rule applies to TCP and TLS declarations withdrawn by a
listener conflict. `bound_tcp_manager_survives_protocol_conflict_without_routes`
covers an initially empty socket and last-route removal during a conflict.
The isolated key never authorizes traffic. Recovery must publish into the
original handle, and deleting the declaration must still permit retirement.

TCP review B1 extended retention to every still-declared raw TCP key.
An invalid `allowedRoutes.kinds` can set `Programmed=False` without a
conflict or PROXY block. With no cached route on the key, the old sweep
removed the manager held by the proxy. Repair then updated a different
manager and the bound port kept returning `NoRouteMatched`.

`ListenerGatewayInfoStore::prepare` subtracts the serving keys from all declared
TCP keys. Retain only an existing manager for the remainder, including
pending admission. A retained key cannot authorize a route. Startup binds
the TCP manager under the existing rebuild lock so a recovery socket cannot
insert a new handle between the existing-key check and the orphan sweep.
Rebuild callbacks use the lock-held helper. `GatewayHandler::rebuild_listener_routes`
also reconciles physical bindings at inventory publication. Both TCP sweeps
include existing suspended handles when the same Gateway temporarily loses
its projection. See the [CG1 retention guard](../../listeners/regression-guards/retained-listener-manager-clearing-wire-coverage.md).
TLS and UDP also retain suspended startup handles and exclude withheld keys from both route sweeps.
The regression
`bound_tcp_manager_survives_unprogrammed_and_pending_declarations` failed
on manager removal before the correction and passed afterward, including
the original handle, full and incremental updates and actual removal.
Recheck when changing the declared-key inventory or either orphan sweep.

These invariants establish clearing, not Gateway delete/recreate recovery on a
retained proxy. PGIS is a logical-owner inventory; it does not prove a socket has
retired. See the [accepted restart boundary](../../listeners/intentional-design/gateway-recreation-requires-restart.md).

## Source rejection and partial-add withdrawal

`apply_l4_partial_update` removes an existing add key before initialization, just
as it does for update, after precollecting all old listeners. Initialization can
now reject an invalid actual Route source; retaining an old add generation would
leave stale traffic active. Remove/update/add precedence and affected-listener
union remain unchanged. Each L4 handler's full publication includes successful
units only. Delta publication removes all touched keys, then adds inputs projected
from final surviving cache units; rejected inputs cannot preserve old plugin
demand. Publication still occurs after releasing the rebuild lock.

Raw manager keys are not canonical backend identities: omitted source namespace
uses the bare Route name as before, while a Service reference inherits `default`.
Existing selected unit Arcs and pinned UDP sessions retain their old lifetime.
The current tables and publication must withdraw the rejected generation; this
does not establish cross-listener/store atomicity or new listener restart behavior.

## Hard boundary — do not fold gRPC or HTTP into this helper

The same boundary as `apply_l4_partial_update`:

- **gRPC** (`grpc/routes_mgr.rs`): `route_cache` is `DashMap<String, Arc<GRPCRoute>>`,
  there is a separate `route_units_cache: Mutex<HashMap<..>>`,
  and rebuild goes via `store_route_table(build_grpc_route_rules_from_units(...))`,
  not `manager.rebuild(&HashMap)`. gRPC and HTTP already have the
  equivalent clear-pass.
- **HTTP** (`http/routes_mgr.rs`): its route-cache and domain-builder shape uses
  `build_domain_route_rules_from_routes` rather than the L4 unit API.

Any "let's also pull HTTP/gRPC into `l4_rebuild`" proposal is rejected for
the same reasons as the partial-update extraction (different per-listener
manager API surface, different rebuild input shape).

## Fix Suggestions Not Accepted

| Suggestion | Why not |
|---|---|
| Merge `rebuild_all` + `rebuild_affected` into one helper with `enum Mode { All, Affected(&HashSet) }` | They differ in four structural ways (PGIS pre-create, initial bucket population, stale-sweep predicate, orphan-sweep). Merging produces a function body the reader must re-bifurcate on every line. Keep the two-fn split. |
| Inline PGIS back into the helper | Breaks test isolation; reintroduces the global singleton dependency the wrapper-parameter design eliminated. |
| Drop the clear-pass; the pre-create loop already creates an empty manager | Pre-create only seeds new entries; entries that pre-existed from an earlier `rebuild_all` retain their `ArcSwap` snapshot from that earlier rebuild. Without the clear-pass, those snapshots survive — F-007 returns. |
| Add a per-family `clear` closure parameter instead of `rebuild_one(&empty)` | `TcpRouteTable::from_routes(empty) == ::new()`, same for TLS/UDP. Reusing `rebuild_one(&empty)` is equivalent and removes one parameter. |
| Fold the bucket-warn message back into "TCPRoute / TLSRoute / UDPRoute has no resolved_listeners…" per family | The `component=` structured field already discriminates. The generic message text is acceptable. |

## Re-evaluation Triggers

- New L4 family (QUIC, SCTP) lands → wire it up via two ~13-line wrappers.
- An L4 family adopts a different per-listener manager shape (owned routes,
  separate units cache, hostname/SNI second axis at the *global* layer) →
  reassess whether it still fits the helper or needs its own orchestration
  (mirror the gRPC carve-out).
- Profiling shows PGIS `all_listener_keys()` is hot enough that even the
  single snapshot per rebuild is a problem → consider caching at the wrapper.

## Reference cases

- F-007 fix commit (this entry's audit) — adds the helper and the clear-pass.
- Sibling pattern: [`l4-duplex-relay-centralization.md`](l4-duplex-relay-centralization.md)
  — the same shape applied to the bidirectional relay loop.
- Sibling pattern: `routes/l4_partial_update.rs::apply_l4_partial_update`
  — established the `&'static str` log-tag + closure callback convention
  this helper follows.
- HTTP canonical clear-pass (the model we mirrored):
  `edgion-gateway/src/routes/http/routes_mgr.rs:375-381`.

## Full-rebuild bucket ownership

`bucket_routes_by_listener` borrows each resource key and unit Arc from the
current DashMap entry, cloning them only when inserting an owned listener-bucket
entry. The DashMap iteration guard already spans that entire iteration, so this
removes one temporary key clone and Arc increment/decrement per cached route
without extending the guard lifetime. Empty-listener routes retain the same
metadata-only warning and are skipped without those temporary copies. Listener
extraction, fanout, publication and the clear/orphan passes are unchanged.

Existing TCP cached-unit identity and UDP multi-listener/schema-sharing tests
cover the ownership boundary. This is cold rebuild work, not a measured
throughput improvement. Re-evaluate if extraction callbacks gain Arc-count
semantics or the iteration guard boundary changes.
