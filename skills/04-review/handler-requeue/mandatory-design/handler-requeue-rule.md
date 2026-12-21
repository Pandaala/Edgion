---
name: handler-requeue-rule
description: Use when reviewing ProcessorHandler implementations; Gateway snapshot consumers must maintain dependency edges with the correct registration, publication, and deletion ordering.
knowledge_type: mandatory-design
---

# Handler Requeue Rule

> Confirmed 2026-03-17 based on actual bug fix in `edgion_tls.rs`.

## Rule

**Any `ProcessorHandler` that reads a Gateway for attachment in `parse()` or `update_status()` MUST also:**

1. Maintain `GatewayRouteIndex` dependencies on apply: ordinary Routes finalize their edge set in `on_change`; EdgionTls registers in `parse` before reading the published Gateway
2. Remove parent membership in `on_delete()`. Ordinary Routes use `RouteAttachment::remove`. EdgionTls and EdgionAcme use `remove_from_gateway_route_index`.

Without this, when the handler processes a resource before its Gateway exists,
`resolved_listeners` (or effective hostnames) will be permanently stale because
Gateway's `after_publish()` relies on `gateway_route_index` to find and requeue
affected resources.

Snapshot-dependent attachments also require registration before the first
Gateway read, so publication cannot miss a dependency while that read is in
flight. HTTPRoute, GRPCRoute, TCPRoute, UDPRoute and TLSRoute add new edges in
parse and keep exact replacement in `on_change`: dropped parents must be
requeued only after `update_status`
updates their attachment counts. EdgionTls registers before reading the published Gateway.

For `ctrl-proc-01`, check both sides of the [requeue mechanism](../../../01-architecture/01-controller/06-requeue-mechanism.md):

- The Controller relays each watched or synthetic EndpointSlice through conf_sync.
  Service reference consumers read the Service for reference validation, so a
  slice readiness change updates Gateway discovery without enqueuing those consumers.
- A Route with identical accepted (Gateway, listener) pairs and the same Gateway
  parents requires no Gateway refresh. Adding or removing an accepted pair
  refreshes its Gateway. Replacing the parent set also requeues dropped Gateway
  keys so a coalesced delete and recreate can clean up the previous generation.

The Route worker tests in `route_backend_refs_test.rs` and
`http_route_test/coalesced_recreate_test.rs` check slice publication and the
Route queue directly, alongside Service-triggered revalidation. On the local
Controller/Gateway topology, `DirectEndpointPortResolution` passed through
serving-port and readiness changes. `TlsRouteAttachments` passed with the
per-listener count checked after reparenting, hostname and listener changes,
and target deletion and recreation.

Revisit the first condition if a Controller handler begins consuming endpoint
contents. Register that consumer for the input it reads. Revisit the second if
Gateway reconciliation begins reading further Route-derived data.

For `controller-route-attachment-gateway-ordering-race`, the regression
`http_routes_converge_after_concurrent_gateway_publication` publishes a Gateway
between an HTTPRoute's empty listener read and its final index update. Both
that route and an earlier sibling must acquire the listener through queued work
after the sources stop changing. The test checks the dependency at the first
Gateway source read, the transport parent status (`Accepted=True`), and the
Gateway's attached route count. FileSystem rejects an HTTPRoute with no
namespace at ingestion so the queued key identifies the original source file.
Reprocessing an unchanged Gateway alone cannot
repair a missed notification because attachment inputs are compared on publication.
Include the Gateway UID, class name and published Kubernetes GatewayClass UID
used by `serving_gateway` in that comparison.
During coalesced replacement, raw ownership notifications can reach Routes before
the replacement is published. A matching new publication must wake those Routes
even when all listener fields are unchanged. See the
[TCPRoute publication regression](../../routing/regression-guards/route-listener-protocol-acceptance-parity.md#tcproute-parent-publication-and-coalesced-edits).

For `controller-grpc-tcp-udp-route-gateway-dependency-order`, the GRPC, TCP
and UDP variants of `routes_converge_after_concurrent_gateway_publication`
exercise this ordering for namespaced sources. Only Gateway parentRefs enter
the index (including defaulted group/kind); a gRPC delegation parent does not
subscribe to a same-name Gateway. TCP and UDP reject multi-rule sources before
listener resolution; adding an edge for an unpublished first generation would
leave no cached route for deletion to clean up. On reparenting, the old Gateway
remains indexed during parse and is requeued after its attached count drops.
The three new first-read assertions failed on the previous handlers; all nine
Gateway route-refresh tests passed with early registration.

GRPCRoute, TCPRoute and UDPRoute skip Gateway-dependent acceptance errors for
an invalid route reference source. Such a route cannot attach. Its validation
diagnostic must remain available even if the Gateway appears after the status
read and the route never receives another notification. The invalid-owner
status regression checks the same source error with missing and present parents.

For `controller-offline-route-namespace-requeue-key`, the source key must also
match the dependency key. FileSystem and direct etcd ingestion reject GRPCRoute,
TCPRoute and UDPRoute documents without a nonempty namespace before raw-store
insertion. Otherwise a bare source named `r` would register as `default/r`:
a Gateway change could miss it or target a same-name sibling. Invalid updates
and deletes use the source path's identity, including the bare key.
The three `offline_route_namespace` regressions passed for parser admission,
FileSystem event and worker isolation, and etcd event keys and raw-store
rereads. The etcd test exercises controller methods without a running server.

## Affected handlers

| Handler | lookup_gateway() in parse() | gateway_route_index in on_change() |
|---------|:--:|:--:|
| `http_route.rs` | Yes (via hostname_resolution) | Yes |
| `grpc_route.rs` | Yes (via hostname_resolution) | Yes |
| `tls_route.rs` | Yes | Yes |
| `edgion_tls.rs` | Yes | Registered in parse before the published Gateway lookup; on_change has no index work |
| `tcp_route.rs` | No. Subscribe in parse before RouteGateway::resolve in update_status | Yes |
| `udp_route.rs` | Yes (via resolve_route_listener_attachments) | Yes |

## How to verify

When adding a new handler that references Gateway:

1. Identify the first raw or published Gateway read in `parse()` or `update_status()`.
2. Verify `RouteAttachment::subscribe` precedes the first ordinary Route snapshot read and `RouteAttachment::finish` runs in `on_change` after attachment counts are updated.
3. Check the deletion order in `RouteAttachment::remove`. After removing parent membership, notify HTTP or gRPC delegation peers before clearing counts and refreshing Gateways.
4. Add a `BothAbsentParentRef` integration test that includes a Gateway requeue cycle

## Background

For ctrl-proc-05 (ARCH-001), five Route handlers repeated the ordering of
registration, replacement and removal. The shared operations in `handlers/mod.rs`
derive kind from the resource and index a missing namespace as `default`.
Keep source validity and publication checks at each call site. A successful
parse alone is too late to register. A denied attachment still needs a parent
subscription. The published selector watcher uses `is_gateway_api_route()`
and EdgionTls to avoid a second manually maintained Route list.

During init phase, resources are processed by independent per-kind Workqueues
in parallel. There is no guaranteed ordering between resource types. After init,
three revalidation mechanisms run:

- `trigger_full_cross_ns_revalidation()` — requeues resources with cross-ns refs
- `trigger_gateway_secret_revalidation()` — requeues all Gateways for TLS cert re-check
- `trigger_gateway_route_revalidation()` — requeues all routes in gateway_route_index

The third was added (2026-03-17) to cover the "Gateway processed before Route
registers in gateway_route_index" timing gap. Without it, Gateway's publication hook
detects changed Listener routing inputs but `get_routes_for_gateway()`
returns empty because no routes have registered yet. The one-time post-init
requeue ensures all registered routes get reprocessed with the Gateway in cache.

See also: `skills/01-architecture/01-controller/06-requeue-mechanism.md` for the full map.

## Also applies to Secret references

Handlers that call `get_secret()` in `parse()` MUST register with
`secret_ref_manager` so that `SecretHandler.on_change()` can requeue them
when the Secret arrives. All current handlers already do this correctly.
