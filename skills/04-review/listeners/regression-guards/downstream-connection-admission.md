---
name: downstream-connection-admission
description: Use when reviewing downstream connection counting, the process-wide max_downstream_connections cap, the ConnectionLimit stream plugin, or the Pingora admission-permit seam.
knowledge_type: regression-guards
---

# Downstream connection admission and exact live counts

## Conclusion and scope

The Gateway counts live downstream connections exactly and can cap them per
process, per physical listener, per TCP route stage, and per UDP listener's
sessions. Both caps are off by default.

- **Process cap**: `server.max_downstream_connections` (gateway-local YAML / CLI,
  `NonZeroU64`, startup-only). One `ConnectionCounter` shared by every Pingora
  listener; admission uses a CAS loop, so a rejected attempt never changes the
  count and the cap is never exceeded.
- **Listener cap**: a Gateway-attached `ConnectionLimit` stream plugin. Each
  physical listener owns an unlimited counter; the socket's `fetch_add` ordinal is
  passed to the Stage-1 chain in `StreamContext::active_connections`, and the
  plugin denies `ordinal > maxConnections`.
- **Route caps**: TCPRoute/UDPRoute-attached `ConnectionLimit`. `EdgionTcpProxy`
  owns a route-stage counter whose slot lives in `handle_connection` for the whole
  relay; `EdgionUdpProxy` owns a session counter whose slot lives in
  `ClientSession`.

Admission order on a listener (`runtime/server/downstream_connections.rs`,
`ListenerAdmissionFilter::admit`): process and listener PROXY-policy guards, process cap,
listener slot, Stage-1 chain. All counters are owned by objects created once per
listener at startup, so config reloads never reset or double-count them.

For gw-core3-01, an explicit invalid policy or shared-key conflict withdraws
new connection admission before publishing Gateway stores. The handler releases
the gate after publishing a repair matching the frozen policy. A key skipped
at startup stays unbound. Check the scope of the transported selection before
inferring that another key is safe. Check actual TCP address overlap too:
logical keys include protocol names, and the process bind IP can replace the
default wildcard. A live wildcard socket can receive connections addressed
to an invalid listener's specific IP even after its logical key disappears.
For `03-record-actual-listener-binds`, startup declarations include Gateways
skipped for a missing GatewayClass. Freeze the TCP endpoints from selected
service contexts under the same lock as the validated policy baseline. After
a skipped wildcard contributor disappears, its address must not participate
in retained-socket overlap checks. The filesystem lifecycle test passed with
the healthy service on `::1` and the withdrawn service on `127.0.0.1` at the
same port. The policy unit tests passed, including
`runtime_withdrawal_blocks_frozen_endpoint_after_removal_or_same_key_move`
for a genuinely selected wildcard.
For `inbound-proxy-unsupported-listener-diagnostic`, apply the same TCP listener
predicate to policy aggregation, prepared-policy lookup and retained endpoints.
Otherwise a stable unsupported listener appears to have disappeared at freeze.
Validate all selected protocols after freezing the snapshot and before constructing
the first service. UDP construction binds its socket and starts a receive task.
The lifecycle script checks that startup reports the original protocol name
before starting a valid UDP listener listed ahead of the unsupported one.
The policy unit test checks the snapshot-change diagnostic when a selected
supported endpoint actually disappears before freeze.
The wire guard for `inbound-proxy-retained-wildcard-integration-test` checks
the Gateway PID's IPv4 wildcard bind and a successful backend response. After
publishing removal of that Gateway, a route-less HTTP declaration restores
the Stage-1 connection view under the same logical key, with an effective
bind of `::1`. A fresh IPv4 request must receive 404 before withdrawal:
a missing connection view would independently reject the socket. An invalid
TCP declaration on `127.0.0.1` at the same port overlaps only the retained
IPv4 endpoint. The test requires EOF or reset after TCP connect and before
sending a request, a healthy independent listener, and HTTP 404 again after
the invalid declaration disappears.
See [policy isolation](../../../01-architecture/02-gateway/inbound-proxy-policy-isolation.md).
The isolated `test_proxy_protocol_policy_lifecycle.sh` passed with real HTTP
traffic on a second listener through invalid startup, withdrawal and repair.
For `04-wait-for-applied-policy`, the admin config cache can report a repair
before the Gateway handler publishes it. Poll the original bound socket for
successful trusted forwarding before asserting both PROXY versions and peer
identity. For a startup-skipped socket, observe the published eligible listener
count change from one to two in the two-listener fixture before probing the
port for continued absence. The full lifecycle script passed three consecutive
macOS runs with these checks.
Valid CIDR and parser changes retain the restart behavior documented in the
policy isolation guide above.

## Rationale and evidence

Pingora's `ConnectionFilter::should_accept` returns a `bool` and nothing observes
the end of the connection (also cloudflare/pingora#994). The Edgion Pingora fork
adds `ConnectionFilter::admit`, which may return an opaque `ConnectionPermit`;
`ListenerEndpoint::accept` attaches it to the accepted l4 `Stream`
(`pingora-core/src/listeners/l4.rs`, `protocols/l4/stream.rs`). The l4 stream is
dropped on every exit path (handshake failure or timeout, PROXY failure,
application end, keep-alive end, H2 close, shutdown), so the permit's slots are
released exactly once. Rejection happens before PROXY parsing and the TLS
handshake. A cancelled admission future (shutdown `select!`) drops its local
slots together with the accepted socket.

## Alternatives and limits

Rejected alternatives: reusing `Stream.tracer` (its `boxed_clone` would release
twice), a separate listener tracer (check and increment in two places), and an
Edgion `ServerApp` wrapper (counts only after the TLS handshake).

Review invariants and accepted limits:

- `ConnectionCounter::acquire` ignores the limit (debug-asserted); only the
  process counter is limited and uses `try_acquire`. The global slot is taken
  before the listener slot so a process-cap rejection never inflates a listener
  ordinal; no test can observe the transient listener slot, so review this order.
- The route-stage and UDP session counters belong to the proxy of one physical
  listener, not to a route, and are never shared between attachments of one
  `EdgionStreamPlugins` resource.
- The bridge accepts a non-inet peer without running the chain; Edgion binds no
  UDS data-plane listener.
- Retirement wakes the UDP session's receiver. Its slot is released when the
  last `Arc<ClientSession>` drops.
- `edgion_downstream_connections_active` counts admitted listener sockets (after
  a successful chain); internal counters also include sockets still in admission.
- Memory-pressure shedding is outside the scope of listener socket admission.
  Per-client concurrency limits are covered by gw-plugrt-05. Idle HTTP/2, slow HTTP/1 headers
  and the h2c preface peek can hold a slot without a deadline; tracked in
  `tasks/todo/downstream-slot-hold-deadlines.md`.

Operator-facing caveats (slot holding while idle or in the handshake, the
shared process cap, UDP spoofing, per-pod scope, plugin ordering, uncounted
admin ports) are canonical in
[gateway-config](../../../../docs/en/ops-guide/configuration/gateway-config.md)
and the
[ConnectionLimit user guide](../../../../docs/en/user-guide/tcp-route/stream-plugins.md#connectionlimit-concurrent-connection-cap).

## Verification and re-evaluation

Unit tests: `edgion-gateway/tests/unit/runtime/server/downstream_connections_test.rs`
(CAS cap under threads, ordinals, fatal-first ordering, release on deny and
cancellation, gauge balance and the `global` reason under a local recorder,
per-listener counters sharing the process counter, listener filter wiring via
`admit_with` with an accepting chain),
`proxy_protocol_policy_test.rs` (a tripped policy rejects before counting or
running the chain), `plugins/stream/connection_limit/plugin_test.rs` (including the
listener/route reason mapping),
`connection_filter_bridge_test.rs` and `routes/tcp/edgion_tcp_test.rs` (ordinal
reaches the plugin), UDP session slot tests in `routes/udp/edgion_udp_test.rs`,
config parse tests, resource and Controller validation tests, and the fork's
`listeners::` tests (permit lifetime, non-inet peer admitted with `None`, permit
kept through a PROXY handshake and released when it fails).
Integration: `Gateway/StreamPlugins` (`tcp_connection_limit_listener`) and
`TCPRoute/StreamPlugins` (`tcp_stream_plugin_conn_limit_route`).

Recorded 2026-11-07 on `feature-10-28` with the fork as a local path patch:
`cargo test -p pingora-core --features connection_filter --lib listeners::`
(29 passed); targeted `cargo test -p edgion-gateway --lib` filters for the
admission, stream-plugin, TCP/UDP route and config modules (all passed);
`cargo clippy --workspace --all-targets` and `cargo check --workspace
--all-targets` clean for the changed code. The global cap has no integration
scenario because the shared topology runs one process configuration.
Re-evaluate when Pingora changes accept ownership, stream wrapping, or the
`ConnectionFilter` contract, or when a listener is created after startup.

## Resolution references

- arch-02: the locked Pingora fork at `f516659` attaches the connection permit
  to the accepted stream. The project [declined a fixed HTTP request ceiling](../intentional-design/http-request-concurrency.md).
  [Memory-pressure shedding](../../../../tasks/todo/gateway-overload-manager.md) remains open.
- gw-plugrt-05: per-listener concurrency cap resolved here; per-IP limiting remains open.
