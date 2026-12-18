# ARCH-002 Refresh every Namespace selector consumer

P1 proposed, behavior defect, Kubernetes only. Baseline f7025a31e. Static evidence, no live traffic reproduction. Independent checks by routes and dispatch.

## Failure and scope

Assume a stable published Gateway with a valid explicit allowedRoutes Namespace Selector and a compatible listener. A valid TCPRoute in another namespace references it. Initially the namespace matches. Remove just the matching label while the Namespace and Gateway remain present. The inverse case starts denied and adds the label.

* The pinned standard Gateway API CRD v1.6.2 lines 2509–2529 defines selection by matching Namespace. It makes no L7 exception. This does not assert support for every route in every CRD channel.
* In edgion-controller/src/conf_mgr/conf_center/kubernetes/controller.rs:509–546,575–616 the watcher updates NamespaceStore, defers refresh until bootstrap and schedules the selector Gateway. Its direct dependent filter includes HTTPRoute, GRPCRoute and EdgionTls. It skips TCPRoute, UDPRoute and TLSRoute even though the parent index tracks them.
* Under sync_runtime/resource_processor/handlers, tcp_route.rs and udp_route.rs:130–150 compute listener attachments. tls_route.rs:82,132 computes per-listener hostnames. All use route_utils.rs:876–958,1054 and the label read at 353. Parent status also evaluates namespace policy at 649. Excluding denied owners would prevent recovery.
* The Gateway worker cannot reliably repair this. gateway_route_index.rs:147–163,197–209 compares listener policy and other attachment inputs, excluding observed labels and attached counts. When these stay equal, gateway.rs:after_publish sends no Route refresh through this comparison. Status-only writes are not source ownership changes.
* edgion-gateway/src/routes/{tcp,udp,tls}/routes_mgr.rs::resolved_listeners_for_route uses the published projection. runtime/matching/route.rs:87–89 leaves explicit selector evaluation to the Controller. TLS also consumes per-listener records in routes/tls/gateway_tls_routes.rs. A stale admission or rejection can persist until another reconcile. Actual traffic also depends on other listener and backend gates. No claim about existing connections, duration or observed traffic.

## Minimal correction and evidence required

Extend the existing typed filter in requeue_selector_gateways to the five Route kinds plus EdgionTls. Use the existing per-event kind/key set and root enqueue. Keep EdgionAcme outside it because route_utils.rs::resolve_acme_listener_attachments uses HTTP-01 listener eligibility and cross-namespace grant checks independently. Do not invalidate the entire listener snapshot, change parent semantics, or introduce another index. The scan can over-notify routes on other listeners of a selected Gateway. Measure before narrowing it.

Extend namespace_relist_and_incremental_changes_defer_refresh_until_gateway_bootstrap in source_lifecycle_tests.rs (currently only three consumer kinds). Demonstrate failure before fixing. Drive label removal and restoration, initial denial, relist, deferred bootstrap, two selector parents, unchanged labels and an unrelated non-selector Gateway. Initial LIST signals readiness. An unchanged incremental update should not trigger refresh. A subsequent LIST schedules refresh even with identical labels when Gateway processing is enabled. Separately characterize absent Namespace behavior including the existing Same fallback. Do not silently change that policy.

Drain real workers without another source event. Check Accepted, attachedRoutes, TCP/UDP exact attachment keys and TLS effective hostnames, then Gateway withdrawal and restoration for new traffic on valid protocol-specific listeners. Verify unchanged listener publication causes no further Route wake, ACME receives no selector-only event and no depth/cycle drop is needed. Existing static selector tests alone cannot establish watcher delivery.

Knowledge boundary: routing/regression-guards/route-listener-protocol-acceptance-parity.md covers HTTP/gRPC snapshot consistency. It does not establish L4 watcher coverage. Keep this change independent of ctrl-proc-05.
