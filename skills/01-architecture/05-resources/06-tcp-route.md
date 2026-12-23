---
name: resource-tcp-route
description: TCPRoute resource — L4 TCP routing and per-listener route eligibility.
---

# TCPRoute resource

> **Common flow**: see [00-resource-flow.md](00-resource-flow.md)

TCPRoute defines L4 TCP-layer routing rules, forwarding TCP connections to backend Services. The Gateway maintains route tables by Controller-resolved `ListenerKey` (listening socket address and protocol), not port alone: listeners on different addresses can use the same port without sharing a table.

## Source code locations

- Controller Handler: `edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/tcp_route.rs`
- Gateway ConfHandler: `edgion-gateway/src/routes/tcp/conf_handler_impl.rs`
- Route manager: `edgion-gateway/src/routes/tcp/routes_mgr.rs`
- Type definitions: `edgion-resources/src/resources/tcp_route.rs`

## Controller-side processing

### validate

1. `validate_tcp_route_if_enabled()` checks the single-rule limit.
2. `TcpRouteBackendRefs::from_route` validates the source identity.

### parse

1. Record cross-namespace references in CrossNsRefManager
2. Register Service references in ServiceRefManager
3. Mark rejected cross-namespace backendRefs (set `ref_denied`)
4. Clear both derived listener fields and subscribe to parent changes before reading any Gateway.

### on_change

Replace dependency edges after the attachment counts have been calculated and requeue affected Gateways.

### on_delete

Clear registrations in CrossNsRefManager, ServiceRefManager, GatewayRouteIndex, and AttachedRouteTracker.

### update_status

Invalid sources and multi-rule routes receive `Invalid` without parent
lookup or derived attachments. Otherwise evaluate each parent against a single Gateway observation per namespace/name
and one Route Namespace label snapshot. Use the same matching listeners for
`Accepted`, `attachedRoutes` and `resolved_listener_attachments`. Derive
`resolved_listeners` from the sorted, deduplicated exact attachments.
Kubernetes requires a published, owned Gateway for serving attachments.
Raw parents can supply diagnostics and owned counts while awaiting publication.
TCP has no hostname match. Backend and plugin errors contribute to `ResolvedRefs`.

## Gateway-side processing

TCPRoute's ConfHandler compiles routes into `GlobalTcpRouteManagers`:

1. **Route compilation**: call `initialize_route()` to compile the shared `Arc<TCPRoute>` schema into a `TcpRouteUnit`; invalid source identity rejects executable compilation before runtime or plugin demand is built
2. **Per-listener management**: based on resolved_listeners, register into the route manager of the corresponding `ListenerKey`
3. **Full / incremental updates**: full_set clears and rebuilds all route caches and listener managers; partial_update collects affected listeners (old + new) and rebuilds only those listeners' route tables
4. Intersect accepted parents with `resolved_listener_attachments` during compilation. At table build time, match only those exact attachments on the current physical key against the serving listener index and select the oldest eligible route, breaking ties by `namespace/name`. Recompute when logical owners change. Recheck the same attachment on connection admission. Policy denial or unavailability cannot promote another route.

See [Gateway TCP route details](../02-gateway/03-routes/03-tcp-route.md) for the canonical table, compilation, and snapshot ownership description.

The Gateway compiles the actual immutable TCPRoute's first-rule effective
references through the canonical owning adapter. Private compiled slots retain
original weights, including invalid and denied references. A selected malformed
reference fails as `UnsupportedBackend`; denial takes precedence as `RefDenied`.
Neither reaches backend discovery. Required Service ports are validated before
selection; unavailable live sections remain runtime failures.

Invalid owners remain visible through the Controller's existing raw/status
contract, but create no executable unit or plugin publication demand. Full and
incremental replacements clear stale cache/listener/publication state; an existing
key in the add bucket is cleared before initialization too. Omitted source
namespace preserves the bare manager key while backend identity defaults to
`default`. Retained in-flight units keep their original generation.

## Cross-resource relationships

| Direction | Target resource | Mechanism | Notes |
|---------|---------|---------|------|
| TCPRoute → Gateway | Gateway | parentRef | Route attaches to the Gateway's TCP-protocol Listener |
| TCPRoute → Service | Service | backendRef | Backend target for TCP-connection forwarding |
| TCPRoute ← ReferenceGrant | ReferenceGrant | cross-namespace backendRef | Authorizes cross-namespace backend references |
