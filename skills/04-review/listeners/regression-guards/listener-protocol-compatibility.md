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

Across shared Gateways, the first admitted raw TCP listener owns its
`SharedBind`. A second raw TCP listener with the same resolved address,
port and bind representation reports `Conflicted=True` and `Accepted=False`
with reason `ListenerConflict`, plus `Programmed=False`. The Gateway queue
determines admission order, which can change on restart. Ordinary TCPRoute
attachment remains independent. The [TCP selection guard](../../routing/regression-guards/tcp-connection-snapshot-ownership.md)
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
Gateway. Before merging shared Gateways, `replace_shared_listeners` compares
each eligible TCP service to the first admitted group. A protocol equality
check alone admitted duplicate raw TCP listeners without a dispatch key.
`SharedListenerMember::conflict_with` rejects that pair before HTTP policy
comparison. A rejected newcomer cannot displace an owner.
The existing blocker edges trigger reevaluation after publication or deletion.
Dedicated Gateways and unconstructible classes do not contribute. Preserve
transition times against the final conditions after shared admission,
[deterministic diagnostics](../../status/regression-guards/deterministic-condition-messages.md)
and [ordinary Route attachment semantics](../../handler-requeue/regression-guards/controller-derived-fields-use-processed-cache.md).

## Limits

A positive native status can predate shared admission when an EGC arrives
late. A constructible Gateway marked `spec.sharedListenerAdmissionPending`
requires a refreshed startup snapshot before binding. The runtime Gateway
list and its pinned class resolutions are consumed together. Missing classes
or targets remain skippable. See [startup ordering](../../../01-architecture/02-gateway/01-startup-shutdown.md).

The Gateway reads `spec.currentStatus`. `startup_listener_priority` omits
conflicts. A native readiness failure can still reserve a recovery socket
unless another TCP protocol already owns the same logical and actual
endpoint. Wildcard overlaps, inconsistent address representations and two
admitted services with different keys and overlapping binds still fail startup. The Controller
cannot infer the process default bind IP. Follow the
[bind representation contract](../../../02-features/02-config/01-gateway-config.md)
and [restart requirement](../compatibility-constraints/listener-port-set-frozen-at-startup.md).

## Verification and re-evaluation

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

Raw TCP duplicate detection uses the exact bind representation. A rejected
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

`shared_tcp_admission_keeps_the_incumbent_until_withdrawal` reproduced the
missing conflict before the duplicate TCP check. It exercises both orders
and automatic reevaluation. The separate-bind test covers dedicated Gateways,
distinct IPs and ports, and the inherited-address boundary.

Both tests passed in the Controller processor suite. The local
`SharedHttpPolicyAdmission` run with inbound PROXY disabled verified TCP echo
from A while B reported `ProtocolConflict` and then `ListenerConflict`.
Both TCPRoute parents remained accepted. After A left, B returned HTTP 200
over the same TCP socket. Restoring the original conflict restored the echo.
This exercises a continuously retained listener, without extending the
[Gateway recreation contract](../intentional-design/gateway-recreation-requires-restart.md).

Recheck when protocol multiplexing, bind identity, shared admission,
status projection or native recovery priority changes.

## Resolution references

- `ctrl-proc2-01` — fixed transport separation and protocol conflict reporting
  before incompatible services could reach startup.
- `tcp-route-ineligible-owner-selection` — reject competing raw TCP listeners at shared admission.
