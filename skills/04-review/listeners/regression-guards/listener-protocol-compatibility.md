---
name: listener-protocol-compatibility
description: Check listener transport separation, protocol conflicts, shared admission and startup fallback.
knowledge_type: regression-guards
---

# Listener protocol compatibility and shared admission

## Conclusion and scope

On one resolved local address and port, UDP has its own socket. A single
Gateway cannot combine different TCP-based protocols on the TCP socket.
All members of that mix report `Conflicted=True` with `ProtocolConflict`,
`Accepted=False` and `Programmed=False` under ordinary admission. A healthy
UDP or other-port sibling remains eligible. Native PROXY policy conflicts
retain their diagnostic priority. Within one HTTP, HTTPS or TLS protocol,
only identical hostnames conflict. TCP and UDP ignore hostnames.

Across shared Gateways, every otherwise eligible duplicate on the
same `SharedBind` conflicts. The bind includes address, port, inherited or
explicit representation, and datagram or stream transport. Within a protocol,
TCP and UDP have no hostname distinction. HTTP, HTTPS and TLS use the normalized
listener hostname including a missing value. Distinct wildcards and exact names
can coexist. All members of each indistinguishable set are rejected.
Each reports `Conflicted=True` and `Accepted=False`
with reason `ListenerConflict`, plus `Programmed=False`. After reconciliation
no new connection can select either listener. Ordinary TCPRoute attachment
remains independent. The [TCP selection guard](../../routing/regression-guards/tcp-connection-snapshot-ownership.md)
also covers listeners rejected for other reasons.

## Rationale and evidence

The [vendored Gateway API](../../../../config/crd/gateway-api/gateway-api-standard-v1.6.2.yaml)
distinguishes listener identity from implementation compatibility. A TCP
listener cannot share its socket with HTTP, HTTPS or TLS. Edgion also lacks
a multiplexer for HTTP with HTTPS or TLS, or HTTPS with TLS passthrough.
The old address-only index compared hostnames for every pair. It rejected
hostless TCP plus UDP and missed incompatible protocols with different names.

`GatewayHandler::parse` registers the transport and normalized protocol.
`ListenerPortManager::detect_conflicts` checks the whole group within a
Gateway. The vendored Gateway API's distinctness rules also apply to merged
Gateways and prohibit choosing a winner among indistinguishable listeners.
The earlier duplicate check excluded only the later raw TCP declaration.
In [all-serve mode](../../../01-architecture/01-controller/03-config-center/02-kubernetes/01-ha-mode.md)
each replica publishes its own `spec.currentStatus` before the leader check
for status persistence. Opposite arrival orders could permanently select
different Services even after replaying the leader's status.

`replace_shared_listeners` now keeps `Duplicate` members in the exact
bind group even while rejecting them. Index native eligibility before shared
rejection so a rejected member stays visible to its peers. Changes requeue
the matching peers on old and new binds through the single Gateway
queue. An unchanged replay triggers no further membership work. The full
group drives reevaluation independently of the bounded diagnostic sample.
Protocol and service policy conflicts retain their directional blocker edges.
HTTP, HTTPS and TLS co-owners must resolve to the same EGC target. Preserve
[the startup binding](../../../01-architecture/02-gateway/egc-consumer-scope.md)
when a GatewayClass changes independently of the Gateway snapshot.
Process duplicate declarations before healthy siblings so list order cannot
give a duplicate peer authority over an unrelated host. Policy-blocked
members remain discoverable by identity but cannot select a protocol or
service policy. Removing the last duplicate schedules fresh policy evaluation.
Until that evaluation admits the survivor, it cannot displace an admitted
peer on another hostname. A hostname count alone used to promote the
survivor during the gap between deletion and its queued reconciliation.
Keep the rejection reason on the indexed declaration. Also check current
hostname counts because a newly duplicated incumbent may still await its
first requeue. Duplicate declarations continue to reserve their protocol.
Dedicated Gateways and unconstructible classes do not contribute. Preserve
transition times against the final conditions after shared admission,
[deterministic diagnostics](../../status/regression-guards/deterministic-condition-messages.md)
and [ordinary Route attachment semantics](../../handler-requeue/regression-guards/controller-derived-fields-use-processed-cache.md).

## Limits

A positive native status can predate shared admission when an EGC arrives
late. A constructible Gateway marked `spec.sharedListenerAdmissionPending`
requires a refreshed startup snapshot before binding. Pending owners cannot
contribute serving entries until shared admission is complete. The runtime Gateway
list and its pinned class resolutions are consumed together. Missing classes
or targets remain skippable. See [startup ordering](../../../01-architecture/02-gateway/01-startup-shutdown.md).

The Gateway reads `spec.currentStatus`. `startup_listener_priority` omits
conflicts and unsupported TLS modes, even if status is absent. TLSRoute
requires explicit passthrough. Omitting the mode defaults to termination.
A native readiness failure can still reserve a recovery socket
unless another TCP protocol already owns the same logical and actual
endpoint. Wildcard overlaps, inconsistent address representations and two
admitted services with different keys and overlapping binds still fail startup. The Controller
cannot infer the process default bind IP. Follow the
[bind representation contract](../../../02-features/02-config/01-gateway-config.md)
and [restart requirement](../compatibility-constraints/listener-port-set-frozen-at-startup.md).

## Verification and re-evaluation

`shared_indistinguishable_listeners_reject_all_then_restore_the_survivor`
drains the Gateway workqueue in both input orders for HTTP, HTTPS, TLS
passthrough and UDP, with a healthy sibling and subsequent recovery.
`duplicate_hostname_precedes_policy_and_cannot_choose_policy_for_another_host`
checks two catchalls with incompatible HTTP settings.

`duplicate_survivor_waits_for_policy_admission_in_both_replay_orders`
drains the real Gateway queue with and without an incumbent replay ahead
of the survivor. Check H2 and redirect mismatches, stable replay and recovery
after compatibility or withdrawal. The duplicate phase of
`SharedHttpPolicyAdmission` checks traffic on the healthy host. Only the
processor test controls the replay order.

On 2026-12-23 the manager replay and queue regression both failed before
the change. The queued replay rejected the healthy host for `enableHttp2`.
After the fix all 35 selected Controller listener manager, shared Gateway
and survivor tests passed. The local macOS `SharedHttpPolicyAdmission`
run also passed, including healthy host traffic and the cache residue check.
This checks removal after both duplicates
reported conflicts. It does not establish a winner for arbitrary
interleavings before those initial observations converge.

The Controller processor tests cover all four reported pairs, shared owner
withdrawal, mixed TLS modes and stable condition timestamps. Gateway startup
tests check fallback ordering, separate transports and the final overlap error.
The late EGC regressions cover zero, one and two processed Gateways. A
competing invalid HTTP listener in `SharedHttpPolicyAdmission` exercises the
missing certificate preference. Check inherited IPv6 plus explicit IPv4
wildcard in both orders. Keep the mixed representation error when actual
binds overlap and the same-key guard when physical addresses disagree.
HTTP and HTTPS service policy checks still span both bind representations
when the logical ListenerKey matches. Live route publication uses that key
and cannot rerun startup socket selection during a hot update.

Shared duplicate detection uses the exact bind representation. A rejected
listener skipped at startup is absent from `RetainedBind`. When the last
startup owner leaves, `prepare_updates` can trigger `ListenerPolicyTransition`
if inbound PROXY is enabled even when the replacement declares the same policy.
Preserve [inbound PROXY continuity](../../../01-architecture/02-gateway/inbound-proxy-policy-isolation.md).
Reevaluation by the Controller alone cannot establish socket continuity.

During the earlier protocol fix, `SharedHttpPolicyAdmission` passed with the local test
client against the integration stack. It verified HTTP traffic withdrawal
and recovery on a bound port and UDP status. A separate temporary loopback
test with the Controller and Gateway verified TCP and UDP echoes on one port.
HTTP with TCP, HTTP with HTTPS, and HTTPS with TLS passthrough each left their
port closed with both listeners reporting `ProtocolConflict`. Across two
Gateways requesting HTTP and TCP on a fourth port, exactly one owner was
admitted and the port accepted connections.

`shared_tcp_conflicts_converge_across_all_serve_controllers` failed on the
previous implementation because the first listener still served. It passed
in the Controller processor suite after the fix. Two independent runtimes
process opposite orders, release C's TCP port while keeping HTTP, observe
or coalesce A's withdrawal, replay leader status and recover after B leaves.
The test compares semantic status after draining each queue. It does not
run Kubernetes election or establish atomic publication across Gateways.
The separate-bind test covers dedicated Gateways, distinct IPs and ports,
and the inherited-address boundary.

An earlier `SharedHttpPolicyAdmission` run kept A serving while B reported
`ListenerConflict`. That expectation is obsolete. The updated dynamic
scenario checks closure without a backend response during duplicate TCP
admission, unchanged TCPRoute attachments and recovery on a retained
socket. This does not extend the
[Gateway recreation contract](../intentional-design/gateway-recreation-requires-restart.md).

Recheck when protocol multiplexing, bind identity, shared admission,
status projection or native recovery priority changes.

## Resolution references

- `listener-duplicate-survivor-preempts-http-policy` — keep rejected
  duplicate survivors out of service policy until admission.

- `ctrl-proc2-01` — fixed transport separation and protocol conflict reporting
  before incompatible services could reach startup.
- `tcp-route-ineligible-owner-selection` — reject competing raw TCP listeners at shared admission.
- `tcp-listener-all-serve-owner-convergence` (CAND-C-001) — fixed divergent TCP ownership by rejecting every duplicate.
