---
name: gateway-resource
description: Full Gateway resource schema: Listener, protocol, TLS, AllowedRoutes, Status.
---

# Gateway Resource

> API: `gateway.networking.k8s.io/v1` | Scope: Namespaced
> Gateway API v1.5.0 Core resource

Gateway is Edgion's core entry resource, defining a gateway instance's Listeners (listening ports, protocols, hostnames, TLS configuration). It is the attachment point for all route resources.

## Full Schema

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: my-gateway
  namespace: default
  annotations:
    # Edgion extension annotations
    edgion.io/enable-http2: "true"              # Listener-side HTTP/2 (default true)
    edgion.io/http-to-https-redirect: "true"    # Automatic HTTP→HTTPS redirect
    edgion.io/https-redirect-port: "443"        # HTTPS redirect port
    edgion.io/edgion-stream-plugins: "policy-name" # Same-namespace StreamPlugins binding
spec:
  gatewayClassName: edgion                       # Required: name of the associated GatewayClass

  listeners:
    - name: http                                 # Required: unique Listener name
      hostname: "*.example.com"                  # Optional: matched hostname (wildcard supported)
      port: 80                                   # Required: listening port
      protocol: HTTP                             # Required: protocol type
      allowedRoutes:                             # Optional: route attachment rules
        namespaces:
          from: Same                             # Same | All | Selector
          # selector:                            # Required when from=Selector
          #   matchLabels: {}
        kinds:                                   # Optional: allowed route kinds
          - group: gateway.networking.k8s.io
            kind: HTTPRoute

    - name: https
      hostname: "*.example.com"
      port: 443
      protocol: HTTPS
      tls:                                       # Required for HTTPS/TLS protocols
        mode: Terminate                          # Terminate | Passthrough
        certificateRefs:                         # Certificate references when mode=Terminate
          - name: my-cert-secret                 # Secret name
            namespace: default                   # Optional: cross-namespace requires ReferenceGrant
            kind: Secret                         # Default Secret
            group: ""                            # Default core group
        options:                                 # Edgion extension options
          edgion.io/cert-provider: "EdgionTls"  # Certificate source: "Secret" (default) | "EdgionTls"

    - name: tcp
      port: 9000
      protocol: TCP

    - name: tls-passthrough
      hostname: "secure.example.com"
      port: 8443
      protocol: TLS
      tls:
        mode: Passthrough                        # TLS passthrough (no termination)

    - name: udp
      port: 5353
      protocol: UDP

  addresses:                                     # Optional: addresses assigned for requests
    - type: IPAddress                            # IPAddress | Hostname
      value: "10.0.0.1"

  tls:                                           # Gateway API v1.5 gateway-level TLS policy
    frontend:                                    # The only operator-facing frontend mTLS surface
      default:
        validation:
          caCertificateRefs:                     # Required non-empty Secret/ConfigMap references
            - name: client-ca
              kind: Secret
              group: ""
```

## Listener Configuration Details

### Protocol Support

| Protocol | Applicable Routes | TLS Requirement | Description |
|----------|--------------------|-----------------|-------------|
| `HTTP` | HTTPRoute, GRPCRoute | — | Plain HTTP traffic |
| `HTTPS` | HTTPRoute, GRPCRoute | `tls` required | HTTP traffic after TLS termination |
| `TLS` | TLSRoute | `tls` required | Explicit `mode: Passthrough` only. Omission defaults to unsupported TLS termination. |
| `TCP` | TCPRoute | — | Raw TCP traffic |
| `UDP` | UDPRoute | — | UDP traffic |

### TLS Configuration Schema

```yaml
tls:
  mode: enum             # "Terminate" (default) | "Passthrough"; other values are rejected by the CRD
  certificateRefs:       # Certificate list when mode=Terminate
    - name: String       # Secret name (required)
      namespace: String? # Namespace (cross-namespace requires ReferenceGrant)
      kind: String?      # Default "Secret"
      group: String?     # Default "" (core group)
  options:               # Implementation-specific options (JSON)
    edgion.io/cert-provider: String   # "Secret" | "EdgionTls"
  # secrets: [...]       # Runtime-populated (injected by Controller after resolution; users do not fill this in)
```

### AllowedRoutes Schema

```yaml
allowedRoutes:
  namespaces:
    from: String         # "Same" | "All" | "Selector"
    selector:            # Required when from=Selector
      matchLabels: {}    # K8s label selector
  kinds:                 # List of route kinds allowed to attach
    - group: String?     # Default "gateway.networking.k8s.io"
      kind: String       # HTTPRoute | GRPCRoute | TCPRoute | TLSRoute | UDPRoute
```

**from values**:
| Value | Description |
|-------|-------------|
| `Same` | Only allow routes in the same namespace as the Gateway (default) |
| `All` | Allow routes from all namespaces |
| `Selector` | Filter namespaces by label selector |

When evaluating expressions against stored Namespace labels, `In` and `NotIn`
require a nonempty array of strings; `Exists` and `DoesNotExist` accept omitted
values or an empty array. Invalid values shapes or cardinalities do not match.
A valid `NotIn` still matches a Namespace without the selected label key.

## Status Schema

```yaml
status:
  addresses:                              # Assigned addresses
    - type: IPAddress
      value: "10.0.0.1"
  conditions:                             # Gateway-level conditions
    - type: Accepted                      # Resource accepted
      status: "True"
      reason: Accepted
    - type: ListenersNotValid             # True when there is a port conflict
      status: "False"
      reason: Valid
  listeners:                              # Per-Listener status
    - name: http
      supportedKinds:                     # Route kinds supported by this Listener
        - group: gateway.networking.k8s.io
          kind: HTTPRoute
      attachedRoutes: 3                   # Number of attached routes
      conditions:
        - type: Accepted
          status: "True"
        - type: Conflicted                # Port conflict
          status: "False"
        - type: ResolvedRefs              # Certificate references resolved
          status: "True"
```

## Listener Conflict Detection

Within one Gateway, compare the local address, port and transport. UDP and TCP
can use the same port number. TCP and UDP each allow only one listener per
transport and port regardless of hostname. For a single HTTP, HTTPS or TLS
protocol, only identical hostnames conflict, including two absent hostnames.
Edgion does not multiplex different TCP-based protocols. Each member of such
a group gets `Conflicted=True` with reason `ProtocolConflict`, `Accepted=False`
and `Programmed=False`. A shared Gateway cannot join an admitted TCP service
on the same logical address and port with a different protocol. The first
admitted group stays in place. Conflict messages show up to four peers and
the omitted count. All owners still participate in reevaluation.

Across shared Gateways the same uniqueness rules apply to an exact bind.
TCP and UDP each allow one owner. HTTP, HTTPS and TLS allow distinct
hostnames. Identical names compare case-insensitively, including a pair
of catch-all listeners. Indistinguishable declarations all receive `Conflicted=True` and `Accepted=False` with reason
`ListenerConflict`, plus `Programmed=False`. No listener wins by queue order.
The Controller reevaluates the group when membership changes. A single
remaining listener can serve on a retained socket. A socket skipped at
startup requires a Gateway restart.
Route parent acceptance remains independent of this runtime eligibility.

An inherited process IP and an explicit IPv4 wildcard belong to different
admission groups. They can serve different protocols on disjoint sockets.
Follow the [bind representation rules](../02-config/01-gateway-config.md)
when two Gateways use the same socket.

A shared HTTP, HTTPS or TLS socket requires the same GatewayClass `parametersRef` target across all owners, including the distinction between built-in defaults and a named config. Changing that target requires a Gateway restart. Updating the selected config in place is supported.

For these listeners in one shared Gateway process, the first eligible compatible group processed by the Gateway queue establishes the effective service policy. An incompatible later listener receives `Accepted=False` with reason `SharedListenerPolicyConflict` and `Programmed=False`; its message identifies the blocking Gateways and differing policy field. Healthy sibling listeners remain enabled. Blocker updates and deletion requeue dependent Gateways to reevaluate admission; processing order is reconsidered after Controller restart. Dedicated Gateways are isolated from this shared-service arbitration. Gateways whose published class or parametersRef cannot construct a service do not contribute blockers; existing EGC-to-Class-to-Gateway requeues reevaluate them after publication.

Ordinary HTTPRoute/GRPCRoute acceptance and attachment resolution retain their existing semantics, without a new Gateway Ready precondition. The data plane excludes rejected listeners from routing, TLS and redirect matching, including when a Route still carries its original attachments.

Configuration recovery does not rebuild physical services. New ports or changes between HTTP, redirect, and H2 service behavior retain the existing Gateway restart requirement.

## Edgion Extension Annotations

| Annotation | Value | Default | Description |
|------------|-------|---------|-------------|
| `edgion.io/enable-http2` | `"true"\|"false"` | `"true"` | Listener-side HTTP/2: HTTP listener enables h2c, HTTPS listener enables ALPN h2. Does not affect the backend protocol (the backend is determined by Service `appProtocol`). |
| `edgion.io/http-to-https-redirect` | `"true"\|"false"` | `"false"` | Automatic HTTP→HTTPS redirect |
| `edgion.io/https-redirect-port` | `port` | `"443"` | HTTPS redirect target port |
| `edgion.io/edgion-stream-plugins` | `name` | — | Unqualified Gateway-local StreamPlugins only |
| `edgion.io/edgion-plugins` | comma/space-separated references | — | HTTP plugins in the Gateway namespace, optionally qualified with that namespace |
