---
name: tcp-connection-snapshot-ownership
description: Use when reviewing TCP connection route selection lifetime and context-owned upstream address construction.
knowledge_type: regression-guards
---

# TCP connection snapshot ownership

## Conclusion and scope

`EdgionTcpProxy::handle_connection` obtains its owned `Arc<TcpRouteUnit>` through
the private synchronous `select_route_unit` helper. The table guard is dropped
before stream-plugin evaluation, upstream connect, or relay can suspend. A
connection keeps its selected schema and compiled runtime generation through
admission, backend selection and peer preparation. After copying keepalive into
the peer, it explicitly drops its unit Arc before upstream connect and relay.
New connections select from the latest table.

`resolvedListeners` puts candidates in a physical listener bucket. An accepted
parent can still refer to a conflicted Gateway listener in that bucket.
Selecting the smallest key before checking ownership let a conflicted
`a-route` hide a healthy `z-route`. `TcpRouteTable::from_units` now uses
`check_gateway_listener_match` on exact accepted attachments for the current
physical key before choosing the oldest eligible route. Ties use the
canonical `namespace/name` key. The table retains every unit and the
selected route and attachment indices when a match exists. `GatewayHandler`
rebuilds TCP tables on changes to logical listener membership or constraints
even if the physical key survives.

An unqualified parent A can be accepted through A/Q while B/P puts the
same route into P's table. That combination cannot authorize A/P. The
Controller checks Namespace labels through `RouteGateway::evaluate` and
`validate_on_gateway` during `TcpRouteHandler::update_status` and publishes
`TCPRouteSpec.resolved_listener_attachments` alongside the physical key union.
`TcpRouteUnit::from_route` intersects that projection with the current
Controller's accepted Gateway references, preserving their order and checking
namespace, name, section, port and TCP protocol. Absent attachments grant
nothing. The live check receives only the selected attachment's narrowed
parent, even if another parent would pass on a newer policy snapshot.
See [declared parent ports](runtime-parent-port-eligibility.md) and
[Namespace updates](route-listener-protocol-acceptance-parity.md).

TCP review A1 found that a GatewayClass with missing configuration could
leave native listener conditions positive while the Controller excluded
that Gateway from shared admission. Its earlier-sorting route displaced
the admitted owner and then failed policy lookup. The common
`gateway_listener_entries` projection now withholds pending raw TCP
listeners from both the routing and plugin indexes. The class or EGC
arriving alone cannot admit the listener. Wait for the Controller's Gateway
publication clearing `sharedListenerAdmissionPending` and check its conditions.

Policy availability and plugin decisions never affect ranking. The connection
still rechecks the selected owner and policy against its live publication.
Missing policy, denial or a stale selection during publication must stop the
connection without trying a second route. The two publications are independent.

The upstream address String is moved into `TcpContext.upstream_addr` before
address validation and borrowed for `BasicPeer` construction. Unsafe-address
failures retain the same diagnostic address and bounded denial reason. No
additional copy of the formatted address is needed for peer construction.
The source socket address is borrowed from the retained backend for formatting
and synchronous safety validation, rather than cloning its enum. The borrow
ends before connection I/O; backend ownership for outlier completion is unchanged.
Internet socket-address cloning was a value copy, so this is not a heap-allocation
or measured throughput claim.

After a successful connect, the existing synchronous outlier success report is
the last consumer of the backend and its completion token. The connection drops
both local owners before relay. Failure still reports with the same captured
token before returning. The token owns only a policy identity; the canonical
Service backend owns ordinary address/counter/identity data with empty Pingora
extensions. Neither is a completion permit or connection-accounting guard, and
neither has a lifecycle-sensitive drop callback. TCP does not create a
`LbCommitGuard`, `CbPermit` or `HalfOpenProbe` on this path.

## Rationale and evidence

Previously a named route-table guard lived in the async connection function
until it returned. Although `TcpRouteTable::match_route` already returned an
owned unit Arc, a long-lived connection also retained the entire old table and
all its other candidates after a reload. The synchronous selection boundary
limits this retention without copying schema.
This follows [Rust clone guidance](../../../03-coding/02-rust-coding-rules.md)
and complements [configuration-time schema sharing](tcp-route-schema-arc-sharing.md).

## Alternatives and limits

The selected unit must remain alive while admission and preparation borrow its
configuration. The earlier whole-connection retention description was too broad:
the selected backend owns its endpoint independently, keepalive copies durations
and counts, and the later connect/relay path has no route-unit borrow. Its compiled
selector owns slots and WRR storage, with no completion permit or custom drop
callback. Releasing this connection's Arc does not promise immediate deallocation
when another connection or configuration cache still owns a unit. It does not
alter global cache ownership, listener publication,
stream-plugin live lookup, endpoint safety, outlier completion tokens, or
timeout resolution. No TLS/UDP lifetime change or measured latency claim is
implied.

Relay behavior remains owned by the [shared L4 relay](l4-duplex-relay-centralization.md).
TCP maps downstream flush errors to `DownstreamWriteError`; counters measure
bytes read, including bytes awaiting a blocked write, not confirmed delivery.
Clean EOF preserves success; idle closure reports `IdleTimeout`.

## Verification and re-evaluation

Tests in `edgion-gateway/tests/unit/routes/tcp/edgion_tcp_test.rs` exercise the actual
selection helper with Weak references: old-table and unselected-unit release,
selected-unit survival, and new-generation selection after a swap. Ordinary
in-memory duplex streams exercise `TcpDuplexHooks` through the production relay
for a clean bidirectional exchange and paused-clock idle closure while an
upstream write is blocked. Direct callbacks cover every error-to-status mapping
and cumulative counters. These tests use no network or global configuration
mutation, and do not establish a fresh transport integration result.

Historical verification filters for retention: `routes::tcp` (22 passed), `routes::l4_duplex` (21 passed),
and `observe::logs::tcp_log` (4 passed), using
`cargo test --locked -q -p edgion-gateway --lib`. Targeted rustfmt check,
`git diff --check`, and agent-doc validation also passed.

`tcp_pending_owner_waits_for_gateway_admission_after_config_arrives` selected
`a-route` instead of `z-route` before the A1 correction. It passed with both
arrival orders, an EGC-only refresh and a new Gateway decision. The
nonpending missing-policy case still denies without fallback. Recheck both
indexes when changing listener projection or independent class refresh.

`tcp_multi_parent_selection_requires_the_exact_attachment` reproduced
`m/multi` displacing `z/good` on P before the correction. With the correction
the targeted Gateway tests passed for P selecting `z/good` and Q selecting
`m/multi`, including policy scope and Service selection. Removing `z/good`
leaves P unmatched until an A/P attachment arrives. Removing that attachment
withdraws forwarding even when both accepted parents and physical keys remain.
The fixture supplies processed Controller projections. The local
`SharedHttpPolicyAdmission` dynamic scenario passed with real Controller
resolution. New connections on P reached echo, closed after removal, reached
HTTP after the grant, closed after revocation and returned to echo on restore.
Q reached HTTP throughout these changes. A locally conflicted declaration
keeps Q's manager alive during the separate Gateway deletion phase. Removing
its last declaration in the initial fixture reproduced the documented
[restart boundary](../../listeners/intentional-design/gateway-recreation-requires-restart.md).
This run did not exercise Kubernetes Namespace label updates.

`tcp_owner_changes_refresh_selection_on_the_same_socket` reproduced selection
of `default/a-route` instead of `default/z-route` before the fix. It covers
both arrival orders, withdrawal, restoration, changing `allowedRoutes`, an empty
selection, minimum-key selection and missing policy. The targeted Gateway
suite passed all 95 tests, including this case and retained-manager recovery.
Recheck when parent acceptance, listener index
publication, policy lookup or TCP table rebuild triggers change. See the
[shared admission guard](../../listeners/regression-guards/listener-protocol-compatibility.md).

Re-evaluate when selection stops returning an owned unit, connection code loads
another table guard across I/O, prepared peer/backend data borrows the unit, a
unit-owned resource gains lifecycle effects, or relay hook/error semantics change.

Also re-evaluate if endpoint/token destruction gains lifecycle effects, canonical
backend extensions gain resource owners, or relay begins consuming backend state.
The explicit post-completion drops release this connection's references only;
other discovery, policy, selection or connection owners may retain their data.
They do not change token representation or select the deferred completion-token
ownership redesign.

The explicit pre-connect unit drop and post-completion backend/token drops are
established by production ownership boundaries and compiler checks. The existing
Weak-reference selection test checks
generation independence and release after its own final owner is dropped; it
does not drive the production connect path or measure reload-time memory. No
allocation-count, RSS, async-frame-size or throughput improvement is claimed.

## Resolution references

- B0199: TCP connection snapshot retention and redundant address-copy removal.
- `tcp-route-ineligible-owner-selection` — fixed selection before owner eligibility.
- `tcp-route-multi-parent-listener-eligibility` (CAND-G-001) — fixed cross-parent eligibility by pinning an exact TCP attachment.
