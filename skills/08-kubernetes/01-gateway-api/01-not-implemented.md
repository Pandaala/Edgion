---
name: gateway-api-not-implemented
description: List of Gateway API spec features that Edgion explicitly does not implement, with rationale
---

# Gateway API — Features Not Implemented

This file records Gateway API spec features that Edgion has evaluated and decided not to implement.

> **Authoritative source:** the declared vs. skipped feature *lists* live in the
> `SUPPORTED_FEATURES` / `UNSUPPORTED_OR_SKIPPED_FEATURES` constants in
> `edgion-resources/src/resources/gateway_class.rs`. The controller writes them
> into `GatewayClass.status.supportedFeatures`, and the Go conformance suite
> reads the same list via `edgion-tests/conformance/supported_features.txt`
> (kept byte-equal by a Rust unit test). This document only records *why* a
> feature is skipped; do not treat it as the list of record.

## Native CORS on backend references

**Decision: rule-level native CORS only.** Gateway API v1.5.0 marks native CORS
on `HTTPBackendRef` as Extended. Edgion rejects any such placement at the rule
boundary, including mixed policies and zero-weight backends, instead of leaving
preflight and actual responses partially active. Other valid rules remain active.

The pinned conformance v1.5.1 `HTTPRouteCORS` tests cover rule-level filters only;
they remain enabled and do not certify backendRef CORS support. There is no separate
backend CORS flag to remove from the shared feature list. See the
[decision and verification boundary](../../04-review/cors/intentional-design/native-cors-rule-scope.md).

## Programmed / Ready status conditions

**Decision: simplified implementation (completed)**

The Gateway API spec lists `Programmed` as a Core required condition, requiring confirmation that the configuration has been programmed into the data plane. Edgion's Controller-Gateway architecture uses asynchronous gRPC configuration sync (the Gateway actively pulls via Watch/List), so the Controller cannot precisely know whether the Gateway has loaded a specific piece of configuration.

A Controller → Gateway HTTP Pull approach was once evaluated (design completed up to Step 03), but it introduced a brand-new communication path, proto changes, delay queues, and so on; complexity was too high and the approach was not adopted. The design document for that approach has been deleted and no archive copy was retained.

The current simplified strategy: after the Controller processes a resource, it sets `Programmed=True` (because the configuration will be synced down to the data plane via gRPC); when there are listener conflicts, unresolved references, invalid TLS configuration, or other anomalies, it sets `Programmed=False`. This satisfies conformance test requirements but does not mean the data plane has actually loaded the configuration.

- The `Programmed` condition is set at both the Gateway level and the Listener level
- See [skills/01-architecture/01-controller/10-status-management.md](../../01-architecture/01-controller/10-status-management.md) for detailed architectural decisions

## Gateway addresses actual-binding reporting / GatewayStaticAddresses / GatewayOptionalAddressValue

**Decision: not implemented**

The `GatewayStaticAddresses` conformance test requires the Gateway to actually bind to the addresses specified in `spec.addresses`. Edgion is a pre-deployed binary; its listening addresses come from YAML configuration and do not dynamically change binding behavior based on Gateway `spec.addresses`. This is also limited by the lack of a data plane → Controller status feedback channel.

Current behavior: `derive_gateway_addresses()` copies `spec.addresses` to `status.addresses`, but the data-plane actual binding addresses do not change (they are still determined by YAML configuration). `SupportGatewayStaticAddresses` and `SupportGatewayAddressEmpty` are not declared.

## Cross-type Hostname conflict detection between GRPCRoute and HTTPRoute

**Decision: not implemented**

For intersecting hostnames on the same Listener, the vendored Gateway API v1.6.2 requires accepting
one of the two Routes, preferring the older Route and then the alphabetically
first namespace/name. The rejected Route must report `Accepted=False` for that
parent. Edgion does not implement this cross-type admission decision.

At request time, native gRPC uses HTTPRoute matching when no eligible GRPCRoute
covers the request hostname. If a GRPCRoute covers the hostname but all its
eligible rules miss, the Gateway returns `UNIMPLEMENTED`. Unmatched gRPC-Web
requests can continue to HTTPRoute matching. See the
[Gateway dispatch policy](../../01-architecture/02-gateway/03-routes/02-grpc-route.md#http-pipeline-integration).

## Gateway infrastructure field

**Decision: not yet implemented**

A Gateway API Extended feature that lets users declare desired infrastructure resources (IP addresses, load-balancer types, cloud-provider parameters, etc.) in `GatewaySpec.infrastructure`. The Gateway Controller then automatically creates / configures cloud resources accordingly.

Edgion is a self-deployed gateway and is not responsible for creating cloud infrastructure resources; there is currently no need for cloud-provider integration.

- Will be considered only when there is a need for cloud-provider integration
- A related tracking item has not yet been filed under `tasks/` (file a new task to drive this).

## ListenerSet

**Decision: not yet implemented**

Gateway API v1.5 introduced `ListenerSet`, allowing other resources to append
listeners to an existing Gateway without modifying the `Gateway` directly, with
authorization controlled via `allowedListeners`, namespace constraints, and
`ReferenceGrant`.

Edgion does not plan to implement this capability for the following reasons:

- Edgion leans toward a single-team or single-control-plane usage model where `Gateway` is managed directly; an independent `Gateway` is more natural than a shared `Gateway` + delegated listener appending
- `ListenerSet` significantly increases resource-model complexity: listener merging, priority, conflict detection, route parentRef semantics, attachedRoutes accounting, and status writebacks all need extensions
- The capability mainly addresses governance for multiple teams sharing a single Gateway, which is not a current proxy-capability gap for Edgion

Therefore:

- Do not declare `SupportListenerSet`
- Do not target ListenerSet conformance tests for now
- If clear demand for multi-team sharing of a Gateway emerges in the future, re-evaluate

## HTTPRoute Multiple Mirrors

**Decision: not implemented**

The Gateway API `HTTPRouteRequestMultipleMirrors` allows a single HTTPRoute rule to configure multiple request-mirror targets simultaneously.

Edgion currently retains single-mirror capability but does not plan to extend to multi-mirror, for these reasons:

- Multi-mirror is a relatively weak need; the benefit does not justify the implementation and maintenance cost
- It increases the complexity of request copying, body teeing, async task management, and log/metric aggregation
- For Edgion's current target scenarios, single mirror already covers most shadow / audit-style use cases

Therefore:

- Do not declare `SupportHTTPRouteRequestMultipleMirrors`
- Do not target the `HTTPRouteRequestMultipleMirrors` conformance test for now
- Keep the existing single-mirror capability; do not extend to multi-target mirroring

## TLSRouteModeMixed

**Decision: not implemented**

Edgion currently enables `TLSRoute` + `TLS listener(mode=Passthrough)`.
The Controller rejects explicit `TLS listener(mode=Terminate)` with
`Accepted=False/UnsupportedValue` while `TLSRouteModeTerminate` is undeclared.
Termination proxy code is retained, but the full-profile follow-up was canceled.

But explicitly does not support `TLSRouteModeMixed`, that is:

- On the same port and within the same listener capability, dynamically deciding per SNI whether a TLS connection is passthrough or terminate

Reasons:

- Requires a single TCP listener to first read `ClientHello` and then dynamically switch the processing path; architectural complexity rises significantly
- Mixing passthrough / terminate on the same entry point increases the troubleshooting complexity of certificate selection, traffic flow, and security boundaries
- Standard Passthrough and the deferred standard Terminate mode cover the intended scenarios without mixed-mode dispatch

Therefore:

- `TLSRouteModeTerminate` is not a current conformance target
- `TLSRouteModeMixed` is not a current implementation target and should not be declared in supported features

## GatewayPort8080 / HTTPRouteParentRefPort / dynamic port binding

**Decision: not implemented**

The `SupportGatewayPort8080` and `SupportHTTPRouteParentRefPort` conformance features both require the gateway to dynamically bind non-standard ports (8080, 8090, etc.).

Edgion's Gateway process binds all ports via `configure_listeners` **at startup**. Port binding is a one-time operation: after Pingora services are initialized, new ports cannot be added at runtime. If a Gateway resource is created after the gateway process has started (such as a temporary Gateway in a conformance test), its listening ports cannot be bound.

- Do not declare `SupportGatewayPort8080` (already removed from `conformance_test.go` and `run.sh`)
- Do not declare `SupportHTTPRouteParentRefPort` (already removed from `conformance_test.go` comments, 2026-03-27)
- In the conformance report, `GatewayWithAttachedRoutesWithPort8080`, `GatewayPort8080`, `HTTPRouteListenerPortMatching`, and `HTTPRouteRedirectPortAndScheme` are marked as skipped
- To support dynamic ports in the future, re-evaluate whether Pingora's `Server::add_service` supports runtime invocation, plus the Controller→Gateway sync timing problem

The Gateway API v1.6.2 `GATEWAY-TCP` and `GATEWAY-UDP` profiles also create
listener ports after the Gateway process starts. In an isolated kind cluster,
TCPRoute/v1 on a prebound port 31092 returned the backend PONG, and
UDPRoute/v1 on a prebound port 31101 returned an echo. The official TCP
profile then timed out while testing newly created ports 9310-9312; the UDP
profile also timed out probing newly created port 5300. These are partial
runtime capabilities, not passing profile results. Keep `TCPRoute` and
`UDPRoute` out of `SUPPORTED_FEATURES` until dynamic listener binding is
implemented and the corresponding full profile passes.

## BackendTLSPolicy Conformance

**Decision: implemented (declares `SupportBackendTLSPolicy` and `SupportBackendTLSPolicySANValidation`)**

SAN validation is implemented in `edgion-gateway/src/tls/validation/backend_san.rs`
and is now advertised. (Earlier revisions of this note said SANValidation was
"not yet declared"; that was stale.)

Both data-plane and control-plane status are implemented:
- `ancestorRef` correctly points to the associated Gateway (via the three-step Service → Route → Gateway lookup)
- Supports `caCertificateRefs` of type Secret and ConfigMap
- Conflict detection across multiple Policies on the same Service (sorted by creationTimestamp + name)
- Status reason values match the conformance spec exactly (`InvalidKind`, `InvalidCACertificateRef`, `Conflicted`)
- Route on_change/on_delete automatically requeues the associated BackendTLSPolicy to refresh the ancestor status

Status-reporting limitations: `ancestorRef` pointing to a Gateway means "the control plane considers this Policy to be in effect on this Gateway", but does not mean a data-plane TLS connection will succeed (cert mismatch, backend not supporting TLS, and other runtime issues cannot be reflected in status).

**Scope: HTTPRoute / GRPCRoute only.** BackendTLSPolicy does not apply to TLSRoute. TLSRoute Passthrough transparently forwards the original TLS traffic — the Gateway does not establish a new connection to the backend; TLSRoute Terminate forwards decrypted traffic to the backend by SNI, which is pure stream-level proxying and does not involve L7 backend TLS configuration. For scenarios needing backend TLS (re-encrypt), use HTTPRoute / GRPCRoute + BackendTLSPolicy.

## BackendTrafficPolicy (BTP)

**Decision: not yet implemented (still Experimental; wait for Standard/GA)**

Gateway API v1.3 introduced experimental BackendTrafficPolicy (in the current
v1.5 experimental CRD it is still exposed as `XBackendTrafficPolicy` under
the `gateway.networking.x-k8s.io` API group). Gateway API v1.5 promoted
several features to the Standard channel, but BackendTrafficPolicy is not in
v1.5's Standard/GA promotion list.

The direction of BackendTrafficPolicy is to unify management of backend
traffic behaviors (such as retry budget; later possibly extending to
connection pool, circuit breaker, health check, retry policy).

Edgion has unified these features behind its own namespaced CRD,
`EdgionBackendTrafficPolicy` (`edgion.io/v1`, short name `ebtp`,
Gateway-API-policy-attachment style via `targetRefs` — same `DirectSameNs`
attachment model the standard BackendTLSPolicy uses), covering load balancing
(incl. consistent hash and panic threshold), active health check, and outlier
detection (passive ejection), retry budgets, concurrency circuit breaking, and
connection-establishment timeout. Homogeneous same-namespace targets may be
core Services or `edgion.io/EdgionBackend`; the AI kind accepts only the
resilience sections and is never a Route attachment. See
[03-resources/20-edgion-backend-traffic-policy.md](../../02-features/03-resources/20-edgion-backend-traffic-policy.md).
This is functionally equivalent in spirit to the standard BTP direction but is
not the standard `XBackendTrafficPolicy` CRD itself. Connection-pool tuning,
cross-namespace targets, and Route targets remain out of scope.

- Will reconsider migrating onto the standard CRD only after BTP graduates from Experimental to Standard/GA
- The current Edgion-native CRD is usable by users today and does not affect actual functionality
- A related tracking item has not yet been filed under `tasks/` (file a new task to drive this).

## GatewayFrontendClientCertificateValidation (frontendValidation)

**Decision: implemented with strict fail-closed enforcement; conformance declaration awaits a fresh in-cluster run**

The only operator surface is `Gateway.spec.tls.frontend`. The Controller projects it onto matching HTTPS listeners, resolves Secret/ConfigMap references as one complete set, and sets listener status conditions. The Gateway publishes serving and rejecting candidates in the same SNI matcher generation: AllowValidOnly uses `PEER | FAIL_IF_NO_PEER_CERT`, while missing/partial/malformed strict trust rejects before server certificate binding; AllowInsecureFallback uses a custom verify callback that always accepts.

However, in-cluster conformance (image 0.3.2, 2026-06-18) shows the **enforcement** path does not yet conform:

- `GatewayInvalidFrontendClientCertificateValidation` (status for invalid config) — **PASS**
- `GatewayFrontendClientCertificateValidation` (default + per-port enforcement) — **FAIL** (default returns 404 instead of failing the connection; per-port times out)
- `GatewayFrontendInvalidDefaultClientCertificateValidation` (invalid default must impact the HTTPS listener) — **FAIL** (request to the HTTPS listener succeeded with 404 instead of being rejected)

The historical failures above remain useful baseline evidence, but no longer describe the current code. Keep `GatewayFrontendClientCertificateValidation` out of `SUPPORTED_FEATURES` until the standard in-cluster conformance cases are rerun against the new image and pass; then update this record and the supported-feature declaration together.

## GRPCRoute retry.codes

**Decision: not implemented (architectural limitation)**

The gRPC status code (0–16) lives in the `grpc-status` header in HTTP/2 trailers. Status-code-based retries require reading trailers and making the retry decision before the response stream ends, but the Pingora proxy architecture can read trailers only after the response is complete, at which point retries are no longer possible.

Other GRPCRoute retry fields work normally:

- `retry.attempts`: supported (controls the maximum retry count)
- `retry.backoff`: supported (exponential backoff, capped at 30s)
- `retry.codes`: **not supported**; can be filled in YAML but is ignored at runtime, with a warn-level log emitted

Current behavior: when the Controller parses a GRPCRoute, if `retry.codes` is non-empty it logs a warning `"GRPCRoute retry.codes is not yet supported (requires gRPC trailers interception); codes will be ignored"`, then sets `ParsedRouteRetry.codes` to `None`. Retries trigger only on connection error / upstream unreachable; gRPC status codes are not used to differentiate.

- Workaround: configure a retry policy in the client gRPC SDK (such as `retryPolicy.retryableStatusCodes` in the gRPC service config); the client can read trailers in full and retry by status code
- Related code: `edgion-resources/src/resources/grpc_route.rs` lines 526–541

## Multiple GatewayClasses per Controller deployment

**Decision: supported; former limitation superseded**

Edgion serves every GatewayClass whose `spec.controllerName` matches the resolved
deployment identity. Each Gateway uses its own class's parametersRef and
EdgionGatewayConfig. There is no class-name startup selector; the old
`conf_center.gateway_class` key is rejected when present. Independent deployments
retain distinct controllerName values and election domains. Deliberate cross-class
sharing of one physical listener port remains unsupported.

Gateway API permits an implementation to accept only one compatible class when
it can reconcile only one. The former single-class model was an accepted product
boundary, not a specification violation or a demonstrated conformance failure.
The `kubernetes-gateway-class-allow-list` feature expansion also changes Edgion's
private status envelope to one observation per controllerName, retaining foreign
entries without class-based pruning. See
[GatewayClass reporting and publication](../../04-review/status/regression-guards/gatewayclass-reporting-and-publication.md)
and [deployment observations](../../04-review/status/regression-guards/deployment-partitioned-observations.md)
for evidence and verification limits. This support statement does not claim a new
upstream conformance run.

## Conformance profile boundaries

The v1.6.2 full `GATEWAY-TLS` run in isolated kind passed Core 20/20 and
Extended 2/3. The only failure was `TLSRouteTerminateSimpleSameNamespace`
after a targeted run of that case had passed. Keep `TLSRouteModeTerminate`
out of `SUPPORTED_FEATURES` pending a full-profile pass; see
[the TLS conformance report](../../../edgion-tests/conformance/reports/gateway-tls-v1.6.2-kind-2026-09-23.yaml).
Keep HTTP/gRPC and TLS profile runs
separate because their upstream manifests both reserve port 443; see
[02-conformance-testing.md](02-conformance-testing.md).

- `TLSRouteModeMixed` is explicitly not implemented.
- MESH-HTTP / MESH-GRPC are not applicable because Edgion is not a service mesh.
