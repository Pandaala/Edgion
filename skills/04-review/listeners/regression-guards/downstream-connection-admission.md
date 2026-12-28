---
name: downstream-connection-admission
description: Use when reviewing downstream connection counting, the process-wide max_downstream_connections cap, the ConnectionLimit stream plugin, or the Pingora admission-permit seam.
knowledge_type: regression-guards
---

# Downstream connection admission and exact live counts

## Conclusion and scope

The Gateway counts live downstream connections exactly and can cap them per
process, per physical listener, per TCP route stage, and per UDP listener's
sessions. A Gateway listener can also cap the tracked subset per source IP.
All caps are off by default.

- **Process cap**: `server.max_downstream_connections` (gateway-local YAML / CLI,
  `NonZeroU64`, startup-only). One `ConnectionCounter` shared by every Pingora
  listener; admission uses a CAS loop, so a rejected attempt never changes the
  count and the cap is never exceeded.
- **Listener cap**: a Gateway-attached `ConnectionLimit` stream plugin. Each
  physical listener owns an unlimited counter; the socket's `fetch_add` ordinal is
  passed to the Stage-1 chain in `StreamContext::active_connections`, and the
  plugin denies `ordinal > maxConnections` when the aggregate cap is present.
- **Per-source cap (gw-plugrt-05)**: a Gateway attachment can specify
  `perSourceIp.maxConnections` alone or with the aggregate limit. The shared
  resource validator requires at least one dimension in 1..=10,000,000 and
  checks each configured value. The Controller validates fields on enabled
  entries. TCPRoute and UDPRoute have no listener source slot. The Gateway
  rejects such a route chain before any plugin can spend quota. Route
  annotation validation in the Controller does not evaluate the target policy.
  Malformed source blocks decode to a zero source limit so a typed list can
  still reach validation and conf_sync cannot silently drop the source cap.
- **Route caps**: TCPRoute/UDPRoute-attached `ConnectionLimit`. `EdgionTcpProxy`
  owns a route-stage counter whose slot lives in `handle_connection` for the whole
  relay; `EdgionUdpProxy` owns a session counter whose slot lives in
  `ClientSession`.

Admission order on a listener (`runtime/server/downstream_connections.rs`,
`ListenerAdmissionFilter::admit`): process and listener PROXY-policy guards, process cap,
listener slot, optional source slot, Stage-1 chain. Scope owners survive reloads.

### Source identity and lifetime

`StreamPluginRuntime::from_owner_cached` derives source demand only from
executable entries after enable and policy resolution. A front rejection gate
suppresses it. The listener's `StreamPluginConnectionFilter` pins one shared
connection view, canonicalizes the pre-PROXY direct peer (folding mapped IPv4)
and takes one slot for all source limits in that view. A missing peer denies
when a source limit is active. Each plugin compares its own limits against the
captured ordinals in chain order. Gateway ownership and plugin generation
changes never replace the table on a retained physical listener.

`source_connections.rs` keeps a lazy table private to the physical listener.
The same shard lock covers increment, decrement and last-holder removal for
one IP. Atomic capacity reservation limits the entire table to 65,536 live
keys. At saturation reject unseen peers before running the chain. Never evict
a live counter, use a rate bucket's refill deadline, or hold a lock across an
await. A rejected or cancelled admission drops its slot. A successful one moves
it into `DownstreamConnectionPermit` without pinning the compiled runtime.
The table is private accounting inside the listener. Verify reclamation with
the empty-table and concurrent drop tests directly. A clean `cache_residue`
report for published stores does not establish that all sockets closed.

Tracking starts only for admissions using a source-enabled snapshot. Existing
tracked slots survive lower limits, removal, bypass and re-enablement. An
untracked socket never acquires a retroactive slot. This avoids per-peer
accounting on aggregate-only listeners but permits excess live sockets after
activation. A pending admission uses its pinned thresholds. Revisit this
boundary if retroactive accounting, route support or a new identity is needed.

For gw-core3-01, an explicit invalid policy or shared-key conflict withdraws
new connection admission before publishing Gateway stores. The handler releases
the gate after publishing the repaired policy on the same bound endpoint. A key skipped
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
the Gateway PID's IPv4 wildcard bind. Previously a route-less replacement
inheriting `::1` could restore the HTTP connection view after removal.
The [startup bind restriction](retained-listener-manager-clearing-wire-coverage.md)
now rejects that alias for routed HTTP. After the initial backend response
and alias rejection, restore the explicit wildcard without a route. Require
HTTP 404 before withdrawal and after repair so the missing connection view
cannot explain rejection during withdrawal.

A redirect-only service registers no route manager. Its replacement can
inherit `::1` while IPv4 still returns 301. In this case the invalid TCP
declaration on `127.0.0.1` overlaps only the frozen IPv4 endpoint. Both
cases require EOF or reset before sending request bytes during withdrawal,
a healthy independent listener and the original HTTP status of the
replacement after repair. Both variants passed in the complete macOS
`test_proxy_protocol_policy_lifecycle.sh` run on 2026-12-23. Revisit
this probe if redirect admission starts using the same startup bind restriction.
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
For `inbound-proxy-valid-policy-updates`, a mode or trusted CIDR change on a
retained TCP endpoint applies to each handshake that selects its parser action
after publication. A required header remains mandatory, including immediately
after a transition from conditional trust. Invalid policy closes admission
before store publication; repair publishes the valid parser policy before
admission reopens. Recheck these boundaries if the handshake, listener topology
guard, or order of Gateway publication changes.

For `inbound-proxy-retained-bind-ownership`, comparing all declared addresses
can both reject removal of a skipped wildcard and miss two owners exchanging
binds. Freeze the selected Gateway and its constructible same-bind co-owners
at startup deduplication. Verify the primary's bind again before service
installation. A runtime publication checks the primary's effective address
before even the unchanged-policy shortcut. Only when the primary leaves the
key may a startup co-owner establish continuity. All declared addresses still
participate in invalid-policy isolation. Recheck these boundaries if the bind
override becomes listener-scoped or startup selection changes.

The Gateway runtime tests and full PROXY lifecycle script passed with
Pingora locked to `9eb88ed1`. The lifecycle cases exercise
both deletion with Required already active and deletion followed by enablement,
checking the backend identity and the independent listener on the original PID.

Verification with the local fork passed the full/partial GatewayHandler
publication test and the real-process PROXY lifecycle and UDP shutdown
scenarios. The lifecycle scenario checks all six mode transitions on the same
PID and endpoint, v1/v2 identity, CIDR revocation and rollback, and a live
HTTP connection across revocation.

The startup quarantine test uses fresh runtimes and checks the stale-snapshot
diagnostic so a duplicate freeze cannot satisfy the assertion. When switching
a live socket to Required, a plain HTTP request must close during the PROXY
handshake before any HTTP response. An HTTP 400 is a distinct wire outcome.

The pre-PROXY stream-plugin warning uses the canonical Gateway attachment
parser. A whitespace-only annotation leaves the warning inactive. Publishing
a valid attachment afterward emits the warning once on an eligible retained
listener with PROXY enabled, including across repeated publications.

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
- After the availability gate the bridge accepts a non-inet peer without
  running the chain only when no source slot is required. Edgion binds no
  UDS data-plane listener.
- Retirement wakes the UDP session's receiver. Its slot is released when the
  last `Arc<ClientSession>` drops.
- `edgion_downstream_connections_active` counts admitted listener sockets (after
  a successful chain); internal counters also include sockets still in admission.
- Memory-pressure shedding is outside the scope of listener socket admission.
  Idle HTTP/2, slow HTTP/1 headers
  and the h2c preface peek can hold a slot without a deadline; tracked in
  `tasks/todo/downstream-slot-hold-deadlines.md`.

Operator-facing caveats (slot holding while idle or in the handshake, the
shared process cap, UDP spoofing, per-pod scope, plugin ordering, uncounted
admin ports) are canonical in
[gateway-config](../../../../docs/en/ops-guide/configuration/gateway-config.md)
and the
[ConnectionLimit user guide](../../../../docs/en/user-guide/tcp-route/stream-plugins.md#connectionlimit-concurrent-connection-cap).

## Verification and re-evaluation

Local verification for `gw-plugrt-05` on 2026-12-23:

- Five resource and two Controller tests passed, including malformed input,
  configuration round trips, invalid status and recovery. The CRD, condition
  and Stream plugin type guards passed (33, 8 and 2 tests).
- The Gateway Stream, downstream admission and PROXY policy filters passed
  188 tests with one ignored contention measurement. Two targeted TCP/UDP
  aggregate regressions passed. The real Pingora handshake/shutdown and
  TLS-to-TCP ALPN targets passed. Ten repetitions of the five concurrency
  and reclamation tests plus the handshake/shutdown test passed.
- The first dynamic run lost held relays to the shared two-second idle
  deadline. After adding periodic echoes and bounding rejection probes below
  that deadline, two local Gateway/StreamPlugins runs passed all six static
  cases and `GatewayConnectionLimitReload`. A second bound source reached
  the backend while the first was capped. Held sockets verified activation,
  lowering, removal, re-enablement and release. Kubernetes fixtures were
  reviewed only. The optional Kubernetes suite parity check still reports
  pre-existing unrelated inventory differences.
- Independent reviews, formatting, workspace all-target check and Clippy,
  repository guards and the Gateway tracing check passed. The full workspace
  test suite was outside this verification.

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

- arch-02: the Pingora fork (historically `f516659`, now `9eb88ed1`) attaches the connection permit
  to the accepted stream. The project [declined a fixed HTTP request ceiling](../intentional-design/http-request-concurrency.md).
  It deferred [memory-pressure shedding](../intentional-design/http-request-concurrency.md#memory-pressure).
- gw-plugrt-05 / `per-source-ip-concurrent-connection-limit`: the original
  missing-close-callback premise overlooked the fork's permit. Aggregate caps
  still allowed one slow source to occupy all slots. The optional listener
  source cap addresses that gap. The [local per-IP rate limit](../../rate-limit/regression-guards/local-connection-admission-transitions.md)
  controls new admissions separately from concurrent connections.
