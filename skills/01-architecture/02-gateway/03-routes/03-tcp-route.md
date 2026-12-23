---
name: gateway-tcp-route
description: TCP route — per-listener route table, TCP proxy implementation, ConfHandler.
---

# TCP route

## Overview

TCPRoute implements L4 TCP routing without hostname or path matching. Each physical listener preselects one route with a serving logical listener.

## Module structure

```
edgion-gateway/src/routes/tcp/
├── mod.rs                # module entry and type exports
├── conf_handler_impl.rs  # ConfHandler<TCPRoute> implementation
├── routes_mgr.rs         # TcpPortRouteManager / GlobalTcpRouteManagers
├── route_unit.rs         # compiled TcpRouteUnit companion
├── tcp_route_table.rs    # TcpRouteTable: per-listener immutable route snapshot
└── edgion_tcp.rs         # EdgionTcpProxy: TCP proxy implementation
```

## Per-listener route table

`TcpRouteTable` is a minimal immutable snapshot:

```rust
pub struct TcpRouteTable {
    routes: Vec<Arc<TcpRouteUnit>>,
    selected: Option<SelectedTcpRoute>,
}
```

- `TcpRouteUnit` intersects the accepted Gateway parents with `resolvedListenerAttachments` in authored parent order. Each compiled attachment identifies the physical key, Gateway namespace and name, exact section and port. Missing attachments yield no match.
- `TcpPortRouteManager.listener_key` selects the current `GatewayInfoIndex`. For each cached unit, `from_units` checks only attachments on that physical key through `check_gateway_listener_match` with the route namespace and kind.
- `gateway_listener_entries` excludes raw TCP listeners awaiting shared admission from both the routing and plugin indexes, even if native conditions are positive. A GatewayClass or config publication alone cannot make them eligible.
- `selected` holds the route and attachment indices for the oldest eligible route (then the smallest `namespace/name` for ties) or `None`. The table retains all candidate Arcs for snapshot ownership and accounting. No sort or per-connection scan is needed.
- `match_route()` returns the selected unit Arc and its attachment index. Admission checks that exact owner and live plugin policy through `resolve_route_owner_scope`. A stale selection, unavailable policy or denial terminates the connection without fallback.

## Route management, bucketing, rebuild, ConfHandler

`GlobalTcpRouteManagers` caches `Arc<TcpRouteUnit>` by resource key, with
`by_listener → TcpPortRouteManager → ArcSwap<TcpRouteTable>` for publication.
The handler compiles each incoming route generation once. `full_set` clones the
incoming `Arc<TCPRoute>` handle; `partial_update` moves incoming handles through
the shared L4 delta helper. Neither path deep-copies the immutable schema.
The unit retains that schema Arc and owns the compiled backend selector,
stream-plugin store key, and keepalive configuration.

Listener bucketing uses `resolved_listeners`. Full replacement rebuilds all
listener tables; deltas rebuild only affected listeners under the existing
rebuild lock. Startup takes that lock when obtaining the proxy's manager
to serialize its creation with orphan removal. Rebuilds reuse cached units, preserving unchanged siblings' WRR
cursors. A Gateway update that changes TCP owners or their listener constraints
also rebuilds TCP tables even when the physical keys stay unchanged.
Old snapshots retain old units; new schema generations create new
units. A declared TCP key keeps its existing manager through temporary loss
of eligibility, even without any routes. The proxy sees an empty selection
until the same manager is repopulated. See the [shared L4 orchestration](SKILL.md#shared-l4-per-listener-management-tcp--tls--udp)
for bucketing and clear-pass mechanics, and the
[schema-sharing regression guard](../../../04-review/routing/regression-guards/tcp-route-schema-arc-sharing.md).

## TCP service lifetime

Only startup registers a bound raw TCP service. The global listener inventory carries
one small continuity record per registered key. Gateway writers prepare the inventory,
then reconcile those records, publish the inventory and rebuild TCP under
the TCP rebuild lock. Full and incremental TCPRoute sweeps both retain suspended keys
without creating a new manager. Registration confers no route grants.

A unique current Gateway `Accepted=False` with an absent projection can
suspend the same sole owner. A correction must preserve identity, class and
bind representation. A continuous declaration can transfer ownership through
a conflict. Ambiguous or incompatible serving declarations cannot select a
route. A lifetime reset, loss of scope or disappearance of the last owner
clears and detaches the original manager even with stale route references.
The store statistics expose `tcp_routes.binding_count` and `binding_keys`.

Each new TCP connection compares the selected policy scope's configuration
name with the startup EGC target. A retarget fails closed, while updates
within that target still reload. See the [retention guard](../../../04-review/listeners/regression-guards/retained-listener-manager-clearing-wire-coverage.md).

## TCP proxy

`EdgionTcpProxy` is the core TCP proxy implementation:

- Holds an `Arc<TcpPortRouteManager>` and gets the current snapshot via `load_route_table()`.
- Calls `match_route()` once per connection to obtain the compiled unit and its schema.
- Selects a backend through the unit's compiled `backend_finder` and establishes an upstream TCP connection after the existing backend checks.
- Forwards data transparently in both directions, never parsing the application layer.

## Compiled backend boundary

The unit privately couples its actual schema Arc, cold compiled Service targets
and original-index selector. Only the owning Route adapter constructs that
generation; the connection path borrows a selected slot and its checked numeric
Service section, without raw reference cloning or Service-key formatting. All
original weights and occurrences remain, including invalid/denied failure slots.
Denial is checked first. Invalid descriptors (including missing or invalid declared
ports) terminate with `UnsupportedBackend` before discovery; a valid Service whose
live section/endpoints are unavailable retains the existing runtime failure.

Compilation rejects malformed source name/namespace before annotation-derived
runtime or plugin demand. Full publication uses successful units only. Deltas
remove every touched publication key and add only final surviving cache entries,
matching the shared remove/update/add order. Same-key add vacates the old unit
before initialization. Current listener handles are cleared when their route is
withdrawn, while selected old Arcs retain their generation. Raw manager keys keep
omitted namespaces as bare names; canonical backend namespaces default to
`default`. This does not claim atomicity across separate stores or listeners.

The endpoint selector retains live degradation and existing address-safety,
connect timeout, outlier accounting and relay behavior. No retry or upstream TLS
is added. Route-stage stream-plugin evaluation retains its existing ordering.

## Key source files

| File | Responsibility |
|------|----------------|
| `edgion-gateway/src/routes/tcp/routes_mgr.rs` | GlobalTcpRouteManagers, TcpPortRouteManager |
| `edgion-gateway/src/routes/tcp/tcp_route_table.rs` | TcpRouteTable |
| `edgion-gateway/src/routes/tcp/route_unit.rs` | TcpRouteUnit and compiled per-route state |
| `edgion-gateway/src/routes/tcp/edgion_tcp.rs` | EdgionTcpProxy |
| `edgion-gateway/src/routes/tcp/conf_handler_impl.rs` | ConfHandler<TCPRoute> implementation |
