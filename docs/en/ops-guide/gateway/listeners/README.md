# Listeners

How Gateway listeners bind ports, choose protocols, and decide which routes may attach.

## Overview

A `Gateway` declares one or more **listeners**. Each listener binds a `port` and a
`protocol`, optionally constrains traffic by `hostname`, configures TLS, and uses
`allowedRoutes` to control which routes (and from which namespaces) may attach. A single
Gateway commonly mixes several listeners — for example an HTTP listener that redirects to an
HTTPS listener.

`Gateway.status.listeners[].attachedRoutes` counts an HTTPRoute or GRPCRoute once
per matching named listener when the Route's corresponding Gateway parent has
`Accepted=True`. A partially invalid Route still counts if that parent accepts it.
When a Route is rejected, read the reason and message on that parent's `Accepted`
condition. `PartiallyInvalid=True` appears only on accepted parents with dropped
rules. A rejection on one parent does not clear another parent's diagnostic.
The listener's own `Accepted=False` does not exclude an accepted Route. If two
listeners share a port, each counts its matches independently. During policy updates,
the count uses the Gateway configuration evaluated for that parent reference.

## Listener fields

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | Yes | Unique listener name within the Gateway. |
| `port` | int | Yes | Port to bind. |
| `protocol` | enum | Yes | One of `HTTP`, `HTTPS`, `TLS`, `TCP`, `UDP`. |
| `hostname` | string | No | SNI / Host header match. Supports wildcard `*.example.com`. |
| `tls` | object | Conditional | Required for `HTTPS` and `TLS`. Holds `mode` and `certificateRefs`. |
| `allowedRoutes` | object | No | Which route kinds and namespaces may attach. |

### TLS block

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `tls.mode` | enum | For `TLS` | Defaults to `Terminate` for HTTPS. TLS listeners require explicit `Passthrough`. |
| `tls.certificateRefs` | list | Required for `Terminate` | Secret references holding the certificate and key. |
| `tls.options` | map | No | Edgion TLS extensions via `edgion.io/*` keys. |

### AllowedRoutes block

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `allowedRoutes.namespaces.from` | enum | No | `Same` (default), `All`, or `Selector`. |
| `allowedRoutes.namespaces.selector` | object | Conditional | Label selector, used when `from: Selector`. |
| `allowedRoutes.kinds` | list | No | Route kinds allowed (e.g. `HTTPRoute`, `GRPCRoute`, `TLSRoute`, `TCPRoute`). |

## Protocol → route kind mapping

| Protocol | Default route kind | TLS mode |
|----------|--------------------|----------|
| `HTTP` | `HTTPRoute` (also `GRPCRoute` for h2c) | — |
| `HTTPS` | `HTTPRoute` (also `GRPCRoute`) | `Terminate` |
| `TLS` | `TLSRoute` | Explicit `Passthrough` |
| `TCP` | `TCPRoute` | — |
| `UDP` | `UDPRoute` | — |

gRPC does not have its own listener protocol. Attach a `GRPCRoute` to an `HTTPS` listener
(h2 over TLS) or an `HTTP` listener (h2c, cleartext), with `GRPCRoute` in
`allowedRoutes.kinds`. See [grpc.md](grpc.md).

## Per-protocol pages

- [HTTP listener](http.md)
- [HTTPS listener](https.md)
- [gRPC listener](grpc.md)
- [TCP listener](tcp.md)

## Sharing a listener port

Each listener on a Gateway needs a unique `name`. For the same local address and port,
use the following rules.

- TCP and UDP can share a port number. For example, a DNS service can declare both
  `TCP:53` and `UDP:53`. Each transport uses its own socket.
- Multiple HTTP listeners can share a port with different `hostname` values. The same
  rule applies to a group of HTTPS listeners or a group of TLS passthrough listeners.
- Use only one of `TCP`, `HTTP`, `HTTPS` or `TLS` per TCP socket. Give HTTPS termination
  and TLS passthrough separate ports or local addresses even if their hostnames differ.

Within one Gateway, all listeners in an incompatible protocol group report
`Conflicted=True` with reason `ProtocolConflict`, `Accepted=False` and `Programmed=False`.
Other ports and a UDP listener on the same port can still serve traffic.

When Gateways share a process, the Controller keeps the first admitted service and
rejects later incompatible protocols on that address and port. It reevaluates those
listeners when the owner releases the address and port. Restart the Gateway process
to bind a new socket or change the service protocol.

GatewayClasses sharing a socket must reference the same EdgionGatewayConfig or
all omit `parametersRef`. A config named `default` differs from the built-in
defaults. A later incompatible listener reports `SharedListenerPolicyConflict`.
Updating the selected config in place is supported. Changing its name requires
a restart. While an admitted owner points to a different target, the Gateway
suspends routing on that socket. Compatible peers can resume when the
Controller withdraws the conflicting owner or the original target returns.

If multiple shared Gateways declare otherwise eligible raw `TCP` listeners
on the same bind address and port, **all of those listeners stop forwarding
new connections**, including the one that served traffic first. Each reports
`Conflicted=True` with reason `ListenerConflict`, `Accepted=False` and
`Programmed=False`. Use different ports or disjoint local IPs to serve both.
The Controller automatically reevaluates the remaining listener when the
conflict clears. If the Gateway skipped this socket at startup, restart the
Gateway process to bind it.

For one socket, either let every Gateway inherit the process bind IP or set
the same explicit `edgion.io/local-bind-ip` on each Gateway. The Controller
checks these forms separately. Mixing them on one socket fails startup.
Hot updates do not repeat the startup bind checks.

For HTTP, HTTPS and TLS routing listeners, excluding redirect-only services,
if a hot update mixes an inherited address and an explicit `0.0.0.0` on the
same listener, routing pauses for that listener, including
gRPC traffic. Keep the original Gateway and its listener in place. Remove the
conflicting declaration to resume routing without a restart. This recovery
applies when the bind representation is the only conflict.

If you remove the last original owner instead, the remaining Gateway cannot
take over that socket. New connections are rejected even after configuration
resynchronization. Roll the Gateway processes with the desired bind settings.
Existing connections can still receive HTTP 404 after their routes are removed.

If the sole serving Gateway is temporarily rejected, correct it in place.
A second Gateway still waiting for its first admission on that listener
does not prevent recovery. Keep the original Gateway identity, class,
binding and service mode unchanged.

When a conflict clears on an existing TCP or TLS listener, route updates can
resume. With inbound PROXY protocol enabled, replacing the original bind owner
with a Gateway that did not participate in the startup bind can trigger
`ListenerPolicyTransition` and require a restart even with identical policies.

## Edge cases

- **Hostname selection**: a request is matched to the most specific listener `hostname`. A
  listener with no `hostname` matches any host; a wildcard `*.example.com` matches one label.
- **Cross-namespace AllowedRoutes.** The default `from: Same` allows routes from the Gateway's
  own namespace. Use `from: All` to allow routes from any namespace. For HTTPRoute and
  GRPCRoute, `from: Selector` with a configured label selector depends on the configuration source.
  - **Kubernetes.** The Controller reads the Route Namespace's labels once for all listeners
    and parent references in one calculation. If the Namespace is missing, the selector denies
    attachment. Changing a label key or value can revoke old attachments and grant new ones
    when the Gateway receives the updated Route.
  - **File system and etcd.** These sources do not watch Kubernetes Namespaces. With no
    Namespace record, the selector falls back to `Same`. Changing labels in Kubernetes has
    no effect on these attachments.
- **Namespace selectors for L4 routes.** In Kubernetes, changing the labels on a Route's
  Namespace causes the Controller to reevaluate TCPRoute, UDPRoute and TLSRoute attachments
  to listeners using `from: Selector`. Losing the match revokes the attachment. Matching
  again restores it if the other requirements hold. No Gateway or Route edit is required.
- **TLS Passthrough**: for end-to-end encryption to the backend, use protocol `TLS` with
  `mode: Passthrough` and attach a `TLSRoute`. See
  [../../../user-guide/tls-route/overview.md](../../../user-guide/tls-route/overview.md).

## Related documents

- [Gateway overview](../overview.md)
- [GatewayClass](../gateway-class.md)
- [TLS routing (Passthrough)](../../../user-guide/tls-route/overview.md)
