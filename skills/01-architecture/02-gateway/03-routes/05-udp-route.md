---
name: gateway-udp-route
description: UDP route — per-listener route table, client-session upstream pinning, and ConfHandler.
---

# UDP route

## Overview

UDPRoute implements the L4 UDP routing capability of the Gateway API. Each listener selects one route without hostname matching. Sessions pin their selected backend.

## Module structure

```
edgion-gateway/src/routes/udp/
├── mod.rs                # module entry and type exports
├── conf_handler_impl.rs  # ConfHandler<UDPRoute> implementation
├── routes_mgr.rs         # UdpPortRouteManager / GlobalUdpRouteManagers
├── udp_route_table.rs    # UdpRouteTable: per-listener immutable route snapshot
└── edgion_udp.rs         # EdgionUdpProxy: UDP proxy implementation
```

## Per-listener route table

`UdpRouteTable` has the same structure as `TcpRouteTable`:

```rust
pub struct UdpRouteTable {
    routes: Vec<Arc<UdpRouteUnit>>,
}
```

- **Build**: the ConfHandler compiles each schema resource into one
  `UdpRouteUnit`; `from_units` clones the cached units into the listener snapshot.
- **Match**: `match_route()` uses first-match semantics, returning `routes.first()`.
- No hostname dimension (UDP has no SNI-like mechanism).
- Publication places the oldest eligible UDPRoute first. Missing creation times sort first, and ties use ascending `namespace/name`.

## Route management, bucketing, rebuild, ConfHandler

`GlobalUdpRouteManagers` (`route_cache: DashMap<String, Arc<UdpRouteUnit>>` +
`by_listener → UdpPortRouteManager → ArcSwap<UdpRouteTable>`) follows the shared
L4 per-listener management pattern — identical bucketing/rebuild/ConfHandler
mechanics to TCPRoute. See [SKILL.md → Shared L4 per-listener management](SKILL.md#shared-l4-per-listener-management-tcp--tls--udp).

A bound listener requires a unique serving owner. The table builder checks
accepted parent attachments against the current Gateway and listener section.
A temporary admission conflict empties the table while retaining its manager
and cached route units. Restoring the original binding reuses that manager.
New sessions resolve the exact owner again and check the service configuration
target before running stream plugins or selecting a backend.

## UDP client-session proxy

`EdgionUdpProxy` is the core UDP proxy implementation:

- Maintains a per-client `client_sessions` map and pins each active client to one upstream address.
- The first packet for a client loads the current route snapshot, runs route/plugins/backend selection,
  creates the upstream socket/session, and records the selected address.
- Subsequent packets take the session fast path and reuse the pinned upstream without repeating route,
  plugin, or backend selection.
- Sessions expire after 60 seconds of inactivity; each listener is capped at 10,000 sessions.
- Session creation preserves its failure cause: admission denial records
  `SessionLimitReached`, while upstream socket bind/registration failure records
  `UpstreamSocketError` and releases the acquired permit before creating a session
  or receiver. The packet handler forwards these fixed statuses through the
  canonical UDP access log; both failures drop the datagram without retries or
  raw OS error details. Access-log consumers should recognize the socket category
  separately from capacity exhaustion.
- Route, ReferenceGrant and stream-plugin changes therefore affect an existing client after its pinned
  session expires (or is otherwise removed), not on the next datagram.
- Endpoint removal is the exception. Each session records the Service key and section that supplied
  its upstream. The 10-second cleanup pass loads one discovery generation and retires sessions whose
  pinned address that generation proves gone (Service absent or `MissingService`, section
  `MissingRequestedPort`, or address no longer published in a resolved section), with terminal
  status `UpstreamEndpointRemoved`. Indeterminate states (`InvalidEpoch`, other invalid sections)
  keep the session. See
  [UDP endpoint-removal retirement](../../../04-review/listeners/regression-guards/udp-endpoint-removal-retirement.md).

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

The new-session path alone consumes the compiled target. Existing sessions retain
their pinned socket address, activity/retirement rules and expiry; they gain no
backend proof pin or generation-triggered revocation. No retry is added.

## Key source files

| File | Responsibility |
|------|----------------|
| `edgion-gateway/src/routes/udp/routes_mgr.rs` | GlobalUdpRouteManagers, UdpPortRouteManager |
| `edgion-gateway/src/routes/udp/udp_route_table.rs` | UdpRouteTable |
| `edgion-gateway/src/routes/udp/edgion_udp.rs` | EdgionUdpProxy |
| `edgion-gateway/src/routes/udp/conf_handler_impl.rs` | ConfHandler<UDPRoute> implementation |
