---
name: managed-outbound-per-destination-health
description: Use when reviewing ManagedOutboundClient health, passive ejection, active probes, retry endpoint selection, or countTimeout for ForwardAuth, route auth, Guardrail/AiGuard decision services and Webhook LinkSys.
knowledge_type: regression-guards
---

# Managed outbound health is per destination and always time-bounded

## Conclusion and scope

`plugins/http/common/outbound/health.rs::OutboundHealth` owns health for every
`ManagedOutboundClient`. A destination is one ready endpoint of a
`Service`/`ServiceEndpointSlice` target, or the single destination of a URL or
`ServiceClusterIp` target. The call path (`call.rs`) selects one usable
destination per attempt under the
[managed outbound health specification](../../../01-architecture/02-gateway/managed-outbound-health.md).

For attempts with an attributable destination:

- One failing endpoint is skipped; it never gates the rest of the pool. A call
  fails fast as `Unhealthy` only when no destination is usable.
- Passive ejection lasts `ejectionTime × ejection count`, capped by
  `maxEjectionTime`. Ordinary call outcomes leave an existing cooldown intact.
  At the deadline ordinary concurrent selection resumes, subject to active
  health, with a fresh failure streak and retained backoff history.
- All passive failure kinds advance one consecutive counter
  (`unhealthyThreshold`, admitted `>= 1`). An ordinary success breaks the
  streak. Alternating 503 / timeout / 500 can therefore eject a destination.
- `maxEjectionPercent` (default 50, `0` = no cap, minimum one ejectable) bounds
  each new ejection against the locally published ready set at arbitration.
  Shrinking the set preserves existing cooldowns on surviving endpoints.
  Arbitration counts current deadlines.
  An untouched endpoint with an expired deadline has already released capacity.
- `countTimeout: false` stops tokio-deadline, reqwest and body-read timeouts
  from counting. Connect/transport and other body-stream errors always count. A
  response above `maxResponseBytes` is a local limit and records nothing.
- Every attempt records its outcome on its own destination. A retry re-picks
  excluding tried endpoints (Envoy `previous_hosts`) and retargets a clone of
  the built request with `set_ip_host`/`set_port`; templates are not re-rendered.
  Service retries select from the current ready set after backoff. A previously
  attempted endpoint is eligible only while present and usable. An empty ready
  set returns a connection error. Static and authority retries recheck their
  retained destination and return `Unhealthy` if admission fails.
- Active probes cover every destination each tick (bounded concurrency inside
  the abort-only task). Active and passive are independent signals; active
  success at `healthyThreshold` also lifts a passive ejection.

## Rationale and evidence

The former model kept one `healthy` bit per client: one bad pod could fail every
call to a healthy pool, alternating active probes never removed a bad pod, a
passive-only configuration without `backoff` latched forever, `countTimeout` was
never read, and retries reused the failed endpoint (gw-plug3-01). Envoy also
returns ejected hosts to rotation after their deadline. Kong Gateway's passive
Upstream checks require active health checks or operator action to restore a
target. [Envoy ejection algorithm](https://www.envoyproxy.io/docs/envoy/latest/intro/arch_overview/upstream/outlier#ejection-algorithm)
and [Kong Upstream health checks](https://developer.konghq.com/gateway/traffic-control/health-checks-circuit-breakers/).

Request selection is lock-free for closed destinations: an `ArcSwap` snapshot
is rebuilt only when the published `ResolvedServiceSection` `Arc` for the Service
port changes (`EpSliceStore::ready_section_for_port`), carrying over state of
remaining endpoints and pruning departed ones. Before publishing a replacement,
the writer reloads the locally published section under the rebuild lock. A late
picker, probe or failure report can then reuse a newer snapshot built by another
caller, including its endpoints' cooldowns. Admission and percentage
arbitration use the same passive deadline. An ordinary completion has no
separate admission flag to clear.

## Alternatives and limits

- **Upstream-authority mode (deliberate scope).** A Service anchor whose
  EdgionBackendTrafficPolicy sets `upstreamAuthority` dials through
  `AnchorPinnedResolver` and reqwest's per-authority pool (HTTP/2 can multiplex
  calls on an existing connection), so the endpoint is not chosen per call. Such
  calls and their retries skip passive recording because success and failure
  cannot be attributed to a destination. Active probes update the shared pool
  verdict and use `healthCheckHost` when configured. Repeated probe failures
  can suspend the pool even if another pod is healthy. Static URLs still
  participate in passive ejection.
  For gw-plug3-01b, per-endpoint clients and probes were declined to keep
  connection management simple. A retry can reach the same pod. Filtering
  resolver results only affects new connections. Revisit if authority calls
  must avoid an unhealthy pod even when a pooled connection to it already exists.
- No panic routing: with every destination unusable the call fails fast. A panic
  threshold would be a new failure-policy shape (design rule F freeze); for
  fail-closed auth consumers it adds latency without security benefit.
- Ejection duration is linear and the ejection count does not decay; this is
  inherited from the canonical state (bounded by `maxEjectionTime`).
- A destination that still fails at expiry can receive several concurrent
  calls before another streak reaches the threshold. This is the accepted
  cost of timed recovery.
- Active un-eject can let an endpoint with a healthy probe path but failing real
  calls flap between ejected and admitted.
- Health lives in the client. A rebuild resets it. See the accepted
  [HTTP plugin instance lifetime](../../plugin-runtime/intentional-design/http-plugin-instance-lifetime.md)
  for gw-plugrt-02.
- Probe load is now destinations × clients per interval.
- Authority calls run before the health and rate gates render the authority, so
  `edgion_gateway_upstream_authority_rejected_total` also counts calls that would have
  been `Unhealthy`.

## Verification and re-evaluation

Unit tests: `edgion-gateway/tests/unit/plugins/http/common/outbound/health_test.rs`
(concurrent admission at expiry, late success, failure streaks, percent cap,
tried-endpoint exclusion, per-endpoint active verdicts and recovery, unsafe
endpoints, churn carry-over, authority pool) and
`edgion-resources/tests/unit/resources/link_sys/webhook_test.rs`
(`test_passive_ejection_*`). Re-evaluate when the canonical
`PassiveEjectionState` semantics change, when authority mode gains per-endpoint
clients, or when outbound health moves out of the client (gw-plugrt-02).

For `plugin-outbound-quadratic-health-state-carry-over`, discovery groups
sockets by ordered address and the ready-slot projection preserves that order.
Snapshot inheritance advances through both generations once under the rebuild
lock. The churn unit test checks output order, retained object identity, removal
and dial validation of new addresses. Revisit the merge if discovery changes
its ordering or uniqueness contract.

## Resolution references

- `plugin-outbound-ejection-duration-precision`: `PassiveHealthCheck::resolve` floors the base and cap independently before scaling. The `test_passive_ejection_rounds_durations_down_to_seconds` resolver test checks that `1500ms` and `2500ms` yield a one-second base and a two-second cap.

- gw-plug3-01 (2026-11-07, feature-10-28): single latching circuit per pool,
  dead `countTimeout`, retries pinned to the failed endpoint — fixed.
- `plugin-outbound-passive-ejection-late-success`: an ordinary completion used
  to clear a cooldown before its deadline. The current contract preserves the
  deadline even when a previously admitted request succeeds.
- `plugin-outbound-ejection-cap-after-shrink`: using the last pick or probe's
  snapshot allowed a late failure to eject both survivors of a four-to-two
  shrink at a 50% cap. The `shrink_before_failure` and `shrink_after_ejection`
  tests publish EndpointSlice updates on opposite sides of the ejection decision.
- `plugin-outbound-stale-endpoint-snapshot`: a reader that observed A could
  republish A after a different caller selected X. The next lookup then gave X
  a fresh health object. The regression resumes the old read and checks that X
  keeps the same health object and stays out of rotation during its cooldown.
- `plugin-outbound-probe-recovery-admission-mirror`: a stale half-open probe
  could temporarily mark a newly ejected destination available. Timed recovery
  removed the request lease and its separately published admission flag.
- Supersedes [passive-only recovery timestamp CAS](../../concurrency/superseded/halfopen-probe-toctou-cas.md) (F-B02).
