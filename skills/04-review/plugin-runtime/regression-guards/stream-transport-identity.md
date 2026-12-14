---
name: stream-transport-identity
description: Review TCPRoute policy identity after inbound PROXY processing and denial on unsupported attachments.
knowledge_type: regression-guards
---

# Stream transport identity

## Conclusion and scope

gw-core3-02 fixed a TCPRoute identity loss. Behind a load balancer,
Edgion retained the effective client for TCP logging but passed only the physical
peer into stream admission. Clients shared the proxy's source quota and list
and geographic rules could only match the proxy.

## Rationale and evidence

Follow [the two-address rule](../../../../AGENTS.md) and the
[stream schema](../../../02-features/03-resources/14-edgion-stream-plugins.md).
`resolve_transport_client_addrs` consumes the handshake's raw and effective peers.
`EdgionTcpProxy::handle_connection` forwards both to `check_stream_plugins`.
The compiled view requests the second address for active RemoteIp ACLs, global
profiles, per-source Redis limits and Geo rules. Physical identity stays intact.
Disabled and bypassed entries do not request it. Earlier invalid or policy
denial gates retain precedence.

## Alternatives and limits

Never re-read a live trust policy to interpret a completed handshake. An
ordinary TCP connection or a header without a source keeps the transport peer.
Required mode assumes network isolation. A pre-handshake listener and UDPRoute
cannot supply this identity. StreamPluginRuntime denies the entire affected
attachment before any quota consumption, independently of Geo lookup failOpen.
TLSRoute has its own stage. No HTTP header processing is involved.

## Verification and re-evaluation

Check `missing_remote_identity_denies_before_consuming_listener_quota`, the
individual stream plugin source-selection tests and TCPRoute GeoRestriction
`geo_cidr_rule_matches` (native trusted PROXY peer and live source change).
The fix run passed 282 targeted unit tests, 31 CRD coverage tests and eight
plugin condition schema tests. A
standalone loopback test hot-swapped Geo CIDR, IpRestriction and global ACL
policies on the native fixture. Both PROXY v1 and v2 distinguished the denied
and allowed clients only with RemoteIp. Plain TCP remained allowed. Redis key
separation was checked in unit tests. The full GeoRestriction suite could not
start because the host lacked its additional loopback aliases.

Re-evaluate if Pingora changes peer replacement, a new stage supplies a resolved
identity or compilation changes which entries execute.
