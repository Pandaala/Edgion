# ExtProc Service endpoint selection

## Goal

An operator can direct new ExtProc transactions to ready processor Pods behind
a Kubernetes Service. A processor retains its transaction through the last
enabled phase. An external processor address continues to identify a single
logical HTTP/2 destination.

## Configuration and discovery

Set exactly one of `grpcService.target` (a bare authority) and
`grpcService.serviceRef` (a Service name and numeric Service port). The reference
is local to the EdgionPlugins namespace. Unknown fields, including a namespace
override, are rejected. The Gateway consumes its existing Service and
EndpointSlice publication. It accepts ordinary and headless Services with a
resolved TCP port. ExternalName, unavailable sections and empty ready sets
are unavailable destinations. The referenced port is the Service port. The
socket uses the corresponding EndpointSlice serving port. When TCP and UDP share
a Service port number, ExtProc selects the unique TCP port.

## Transport and lifecycle

At the first RPC exchange, take one coherent Service discovery snapshot and
select a ready socket by round robin. Reuse the HTTP outbound path's endpoint
selection primitive. Construct tonic channels lazily. Keep the gRPC authority
at `name.namespace.svc:servicePort` and use `name.namespace.svc` for TLS
verification and SNI, including on reconnect. The HTTP/2 request scheme is
`https` with TLS and `http` with plaintext. Pin the dial to the selected
numeric socket, applying endpoint admission and the captured outbound egress
policy at every connection attempt. Configuration-time TLS validation remains
mandatory. Scope transport sharing to target kind, authority, TLS identity and
egress policy.

Retain at most 64 reusable endpoint channels per Service runtime. When a new
RPC observes a changed section, retire entries whose sockets are no longer ready. Above capacity,
continue selecting from every ready endpoint and replace a random cached entry
on a miss, avoiding deterministic eviction of the next round-robin selection.
An in-flight stream may outlive cache eviction. The cap bounds retained pool
entries and adds no quota on live RPCs. No active transaction is migrated or
replayed. Discovery and lazy connection errors use the existing first exchange
deadline and failureModeAllow handling.

## Acceptance

Two actual processors receive overlapping RPCs while the first connection
remains healthy. Later phases of the first RPC still arrive at its original
processor. Readiness withdrawal affects new RPCs, single-endpoint traffic
reuses its connection, and a subsequent RPC can reconnect. Cover target
exclusivity, namespace isolation, TCP port mapping, pinned TLS name verification,
bounded retention and endpoint sets larger than the cache. External targets
retain their existing DNS and TLS behavior.
