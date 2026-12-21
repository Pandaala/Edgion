---
name: route-listener-protocol-acceptance-parity
description: Use when reviewing Gateway Listener supportedKinds, Route parent acceptance, or attachedRoutes protocol compatibility.
knowledge_type: regression-guards
---

# Route attachment cannot override Listener protocol compatibility

## Conclusion and scope

For Gateway API Routes, a Listener accepts a Route kind only when the kind is
compatible with `Listener.protocol` and, when present, is selected by
`allowedRoutes.kinds`. The explicit kind list may narrow the protocol's Route
set; it cannot expand that set.

The Controller uses the same protocol-and-kind decision for Listener
`supportedKinds`, Route parent acceptance, TLSRoute attachment projection, and
the accepted-only `AttachedRouteTracker`. An incompatible explicit kind is
excluded from `supportedKinds`, sets the Listener's `ResolvedRefs` condition to
`False` with reason `InvalidRouteKinds`, rejects the Route parent with
`Accepted=False/NotAllowedByListeners`, and does not contribute to
`attachedRoutes`.

Non-Route attachments such as `EdgionTls` remain outside
`allowedRoutes.kinds`. A parentRef selecting multiple Listeners remains accepted
when at least one Listener is protocol-compatible and otherwise permits the
Route.

## Rationale and evidence

The [vendored Gateway API v1.6.2 schema](../../../../config/crd/gateway-api/gateway-api-standard-v1.6.2.yaml)
states that each
`AllowedRoutes.kinds` entry must be compatible with the Listener protocol.
Unsupported entries must be omitted from
`ListenerStatus.supportedKinds` and reported through
`ResolvedRefs=False/InvalidRouteKinds`. Route attachment requires the Listener's
`AllowedRoutes` criteria to select the Route, so a protocol-incompatible entry
cannot create an attachment merely because its group and kind strings match.

`route_utils::protocol_supports_route_kind` owns the compatibility matrix.
`gateway::compute_supported_kinds` uses it to validate explicit kinds, while
`route_utils::listener_supports_route_kind` first applies it and then applies
the optional explicit allow-list. Both the L7 parent evaluation and the
TCP/UDP/TLS accepted-only tracker consume that predicate. TLSRoute's
projection retains its additional TLS-only guard as defense in depth.

Before the correction, `listener_supports_route_kind` returned true whenever an
explicit canonical group/kind matched. For example, an HTTP Listener that
listed TLSRoute could produce `TLSRoute Accepted=True` and increment
`attachedRoutes`, even though Gateway status rejected that kind and TLSRoute
projection discarded the non-TLS Listener.

### HTTPRoute and GRPCRoute listener counts

For each Gateway parent, `route_parent_grants` records eligible listener names
during the same evaluation that produces acceptance errors and serving grants.
The two Route handlers replace their tracker entries with the resulting set of
(Gateway namespace/name, listener name) pairs. A Route-wide validation failure
that rejects every Gateway parent clears the previous generation's attachments.
A surviving valid rule can keep a parent accepted and its matching listeners
counted. The count includes Routes with `Accepted=True` for that parent even
when the Listener itself has `Accepted=False`. See the vendored Gateway API
[`attachedRoutes` definition](../../../../config/crd/gateway-api/gateway-api-standard-v1.6.2.yaml#L3432-L3448).

Grant-specific bounds apply separately. In Kubernetes an owned raw Gateway awaiting publication
can contribute counts but cannot issue a grant. A foreign Gateway cannot
contribute counts in that mode.

Previously, a second evaluation of the raw Gateway could see a temporary
restriction while the published Gateway still allowed the Route. Restoring the
policy before Gateway dequeue left the final listener configuration unchanged,
so the Route could retain its grants while a listener kept reporting zero.
HTTPRoute and GRPCRoute evaluate each distinct Gateway parent at most once per status
update, in declaration order. Parent identity includes the defaulted group,
kind and namespace, name, section name and port. Equivalent references reuse
the first evaluation for status, grants and counts. Previously a second read
after a Gateway policy change could overwrite the first parent condition while
leaving its grant and count in place. Distinct parents are evaluated
independently, and the next update reads the current Gateway.

For HTTPRoute and GRPCRoute, namespace selectors across all listeners and
parent references share the first observation of the Route Namespace's labels,
including absence. Each subsequent Route calculation starts a fresh observation
and replaces the entire grant list. The Namespace watcher already requeues
routes referencing published Gateways with selectors, including denied routes.
This gives each Route publication consistent labels while updates propagate.
Gateway snapshots for distinct parents can still differ.

### TCPRoute parent publication and coalesced edits

TCP review B2 exposed the same raw-versus-published race in TCPRoute.
The handler resolved attachments from the published Gateway but read the raw
object again for parent acceptance and counts. A temporary `All` to `Same`
edit restored before Gateway dequeue could leave one all-serve replica
rejecting a parent indefinitely. The final listener inputs did not change,
so the Gateway index had no reason to wake the Route.

`TcpRouteHandler::parse` subscribes before any parent read. During
`update_status`, `RouteGateway` pins the parent observation by namespace
and name across sections. The shared evaluator emits counts and serving
attachments from the same matches that establish acceptance. A raw-only
Kubernetes parent can supply diagnostics and owned counts, never a serving
attachment. TCP keeps its existing Namespace absence behavior. Logical
attachment remains independent of shared listener admission.
Invalid sources and multi-rule TCPRoutes skip parent evaluation so an
unsubscribed, rejected route cannot retain a parent-dependent diagnosis.

During a coalesced Gateway replacement, a Route may observe the new raw
UID while only the old Gateway is published. It must withdraw that parent's
serving attachments until the matching publication. `GatewayRouteIndex`
compares Gateway UID, class name and published Kubernetes GatewayClass UID
alongside listener inputs to wake the Route after publication. A replacement
class can temporarily invalidate ownership of several unchanged Gateways.
The Gateway replacement test timed out waiting for that wakeup
when only listener fields were compared. This covers Controller attachment
refresh and leaves the [proxy restart boundary](../../listeners/intentional-design/gateway-recreation-requires-restart.md)
unchanged.

`tcp_status_counts_and_attachments_follow_the_same_gateway_publication`
failed before the fix with `Accepted=False` on A. It passed after the fix
with both worker schedules, two parents, a second route on A, coalesced
edits and a published restriction followed by recovery. These are in-process
queue tests, without Kubernetes status writes or a live multi-replica cluster.
Recheck when changing parent lookup, the Gateway index or status projection.

### Namespace label changes without listener edits

For ARCH-002 (ctrl-proc-05), Kubernetes `requeue_selector_gateways` must wake
indexed HTTPRoute, GRPCRoute, TCPRoute, UDPRoute, TLSRoute and EdgionTls
consumers of published selector Gateways, including currently denied owners.
The earlier filter missed all three L4 Route kinds. Gateway publication
compares the listener configuration, which excludes observed Namespace labels.
Reprocessing just the Gateway could therefore leave both stale acceptances
and stale denials. EdgionAcme uses separate HTTP-01 attachment rules.

Keep the watcher filter aligned with new consumers of `namespace_allowed_by_policy`.
The regression `namespace_labels_refresh_l4_routes_without_listener_changes`
failed on the missing direct TCPRoute notification before the correction.
It then passed through grant, withdrawal and recovery for all three protocols,
checking Route status, listener projections and tracker counts. The original
test inspected the Route queue only after processing the Gateway, so a future
Gateway wake could mask a missing direct notification.

For `controller-requeue-l4-attachment-status`, the test now checks the queued
`b/route` key before consuming the Gateway item on every label change.
After count feedback it reads `a/gateway` from the processed cache and checks
`status.listeners[].attachedRoutes` for the listener named `listener` against
the same 1, 0, 1 sequence as the tracker. Both queues must drain, including
delayed work. The extended Controller test passed for TCP, UDP and TLS on
2026-12-18. The source lifecycle test also checks that
Namespace relist and deletion do not wake EdgionAcme. These tests run in
process and do not exercise live traffic.

## Alternatives and limits

Keeping separate protocol matrices in `gateway.rs` and `route_utils.rs` was
rejected because it allowed status and projection behavior to drift. Treating
an explicit kind as an operator override was rejected because it violates the
Gateway API compatibility rule and cannot make the data plane serve a different
protocol.

The Route rejection reason remains `NotAllowedByListeners`: no compatible
Listener's `AllowedRoutes` criteria permit the Route. `UnsupportedValue` is not
used for this case; the pinned reason documentation reserves it for an
unrecognized enum value. Listener `InvalidRouteKinds` and Route
`NotAllowedByListeners` describe different objects and must remain distinct.

This guard covers the canonical Gateway API group and Edgion's supported Route
kinds. Adding a custom Route group, a custom Listener protocol, or a new standard
Route kind requires extending the canonical matrix and its tests.

## Verification and re-evaluation

The Controller regression
`explicit_route_kind_cannot_override_listener_protocol` covers mixed compatible
and incompatible Listeners, the all-incompatible rejection reason,
`attachedRoutes` removal, and recovery after restoring a compatible protocol.
`supported_kinds_intersect_explicit_kinds_with_listener_protocol` verifies that
a mixed explicit list retains the valid kind and reports the invalid kind.

On 2026-09-19 both targeted tests passed:

- `cargo test -p edgion-controller explicit_route_kind_cannot_override_listener_protocol`
- `cargo test -p edgion-controller supported_kinds_intersect_explicit_kinds_with_listener_protocol`

The `http_attached_count_uses_evaluated_gateway` and
`grpc_attached_count_uses_evaluated_gateway` worker tests exercise a coalesced
restriction and restoration, duplicate parent references, two named listeners
on one socket, and a subsequently published revocation. They check parent
acceptance, grants and Gateway status after processing queued work.
On 2026-11-30 both tests reproduced a count of zero for the first listener on
the original code. After the fix, all 135 selected Controller tests passed,
including the Gateway queue, Route handlers, shared utilities and ownership
cases. These tests drive the in-process Controller workers.

For `route-rejected-listener-count-regression`, both workers now start the
rejected-listener case with one Gateway parentRef and a new listener name.
The HTTPS listener terminates TLS with a serving Secret and references one
missing frontend CA ConfigMap. Gateway status reports
`Accepted=False/NoValidCACertificate` and zero attachments before the Route
worker runs. After its feedback, the same listener reports one attachment
and the Route parent has `Accepted=True`. Reusing an already-counted name
previously let a stale tracker entry satisfy the final assertion. Both tests
passed. In a negative control, republishing the Gateway without processing
the queued Route made both fail at the final count (zero instead of one).

Re-evaluate this rule when the supported protocol/kind matrix changes, custom
Route kinds are introduced, or attachment tracking stops consuming Route
acceptance results.

## Resolution references

- `route-grants-namespace-label-snapshot` — previously each selector read the
  Namespace store independently. The Route handler regression
  `route_grants_share_namespace_labels_across_parents_and_refresh_on_next_update`
  changes labels between two parent evaluations and checks both Route kinds,
  both directions of a label value change and an initially absent Namespace.
  `renaming_a_namespace_label_during_listener_evaluation_takes_effect_on_the_next_calculation`
  changes a label key between listener checks within a single parent.
  Both passed in the 803-test Controller resource-processor handler suite on
  2026-11-30.

- `route-duplicate-parentref-gateway-snapshot` — the
  `equivalent_gateway_parents_use_one_evaluation_per_route` Controller test
  publishes a restricted Gateway during the first ownership check and checks
  both Route handlers' status, grants, counts and reads across two updates.
  `distinct_gateway_parents_keep_authored_order_and_listener_selectors`
  checks the identity and ordering boundary. Both passed in the 801-test
  Controller resource-processor handler suite on 2026-11-30.

- `route-attached-count-rejected-parent` — the HTTPRoute and GRPCRoute worker
  tests above also replace a valid rule with a malformed ExtensionRef,
  check partial validity and recovery, and verify counts for a rejected Listener.
  Before the fix both workers reported one on each matching Listener after
  the Route parent had become rejected. After the correction both workers
  passed, along with the other tests in the Gateway, HTTPRoute, GRPCRoute and
  shared Route utility modules (255 Controller tests in total).

- `route-attached-count-gateway-snapshot` — HTTPRoute and GRPCRoute counts use
  the evaluated listener identities.

- `route-listener-protocol-acceptance-parity` — fixed on 2026-09-19; source task
  created from the Astra review of
  `scope-tlsroute-effective-hostnames-to-attachments`.
