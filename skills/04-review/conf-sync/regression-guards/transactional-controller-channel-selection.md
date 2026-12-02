---
name: transactional-controller-channel-selection
description: Review Gateway Controller candidate probing, channel publication, TLS reload races, and remote-lap recovery accounting.
knowledge_type: regression-guards
---

# Transactional Controller channel selection

## Conclusion and scope

Gateway conf-sync separates the installed connection from the search for a
replacement. `InstalledChannel` groups address, address-list index, service handle,
and reload generation. Candidate traversal is owned by `EndpointRotator` under the
channel manager's publication lock; it is not evidence that an address is installed.
File-backed credentials have their own publication boundary; see
[installed certificate expiry](installed-certificate-expiry.md) for the current
scrape-time reporting contract. The verification below is historical evidence
for channel selection, not fresh verification of that later correction.

Runtime recovery probes `GetServerInfo` on an on-demand candidate channel
before installing that exact channel. It does not maintain permanent standby
connections or start a second metadata registration. A Controller that cannot
currently publish a `ConfigSyncServer` rejects the probe through its existing
provider gate. This supports leader-only and all-serve serving modes without
duplicating election state in the Gateway.

## Rationale and evidence

The original `conf-sync-rotation-transactional-address-selection` finding identified
two coupled defects: `rotate()` advanced both cursor and lap failures before local
channel construction could fail, and `reload_client_tls()` selected its address
before obtaining the swap lock. An uninstalled candidate could be skipped; a reload
queued during an A-to-B switch could subsequently reinstall A.

The correction uses these boundaries:

- Local TLS/channel preparation does not consume a candidate. Actual failed remote
  attempts advance the search while leaving installed clients untouched. Traversal
  eventually revisits the original address, so its recovery remains discoverable.
  Every immutable address is URI-syntax-checked before shuffling. With mTLS,
  startup and the physical connector also use the same Rustls server-name parser.
  Previously a URI-valid name such as `bad..example` could enter the list and
  stall recovery because its permanent name error retained the candidate.
  Startup identifies the invalid list index before an auto-CA credential retry
  or network probe (`conf-sync-validate-tls-names-before-failover`).
- Failed-lap pauses are consumed once per completed lap and capped with jitter.
  Successful candidate probes do not erase failure history; a current session's
  first valid metadata event does. Thus info-success/meta-failure cannot bypass
  backoff. Local preparation retries have an independent bounded pause.
- A candidate carries both installed-snapshot identity and selection revision.
  Commit and failure accounting reject stale or duplicate results from another
  selection or channel generation. The complete unary response has a deadline;
  the network round-trip holds no swap lock.
- Publication updates cache clients before installing the new snapshot and global
  token, then cancels the old generation. A finite spawned publisher finishes even
  if its awaiting caller is cancelled; task failure is not reported as success.
- TLS credential refresh installs material for future dials independently of
  remote availability. It leaves address selection and healthy streams alone.
- Installing a newly probed channel bumps the generation even when its address
  equals the old address. In particular, a stable Kubernetes Service address
  may select a different Controller on each new transport connection.

### Kubernetes leader-only handoff

`conf-sync-01-kubernetes-leader-handoff` identified two conditions that can
coexist: the old Controller withdraws its local provider and stays alive, and
the leader Service changes endpoints while an existing HTTP/2 connection still
reaches the old Controller. Polling the old provider cannot reveal another
replica's server ID. Opening a new RPC on that transport can still reach the
replica that withdrew.

Retiring the leader-only serving epoch ends its resource and metadata streams.
The metadata session drives recovery using a new connection, including with a
single Service address. A probe landing on a non-serving replica retries. The
Gateway retains applied config during disconnection and probe failures; after
publication, the per-kind loops obtain fresh snapshots. An all-serve replica
continues its existing serving epoch across Lease transfer.

### Single-address bootstrap

`conf-sync-single-address-bootstrap-handoff` exposed the same transport pinning
before the first successful `GetServerInfo`. The single-address bootstrap branch
cloned the installed client after each rejection. A responsive, withdrawn peer
could therefore consume all 20 attempts even after a new peer became reachable.
This applies to any configuration center behind the configured address.

Bootstrap probes the initial channel once. After failure it prepares a fresh
candidate for each retry and uses the shared generation-checked publisher to
install the exact channel that returned server info. Single-address startup
waits two seconds before each retry. Each physical TLS dial checks the current
mount and can fall back to an already validated identity within its validity
window. A credential refresh alone does not retire a healthy channel.
The first attempt and all retries share a budget of 20. Multi-address and
established-session recovery keep their failed-lap pacing.

The `conf_sync_failover` wire test checks that a responsive, unavailable peer
receives 20 probes on successive new connections. The Kubernetes handoff test's
`--scenario cold-start` checks that the original Gateway synchronizes with B
and applies a later route edit alongside a fresh control Gateway.
The `conf_sync_payload_client` mTLS test removes the key file after initial
construction. Reload fails, then a rejected first probe is followed by a
successful redial carrying the installed identity and its original validity.

On 2026-12-01 both wire tests passed. In the OrbStack cold-start scenario,
the previous image exhausted all 20 attempts while the control Gateway served
B's updated redirect. With the corrected Gateway, the original process reached
B and both Gateways applied the subsequent redirect change.

Owning code: `edgion-gateway/src/conf_sync/conf_client/{grpc_client,rotation,mod}.rs`
and the narrow bootstrap caller in `edgion-gateway/src/cli/mod.rs`. Controller
service eligibility is implemented by `ConfigSyncGrpcServer::get_server()` and
the provider/lifecycle; no new health RPC or wire fields are required.

Authority: [graded design rules](../../../00-design-rules.md), especially concurrency
and no locks across network round-trips; [Gateway-side architecture](../../../01-architecture/03-controller-gateway-link/02-gateway-side.md).

## Alternatives and limits

A successful probe is point-in-time serving evidence, not a leadership lease or a
guarantee that subsequent List/Watch calls succeed. The server remains responsible
for serving eligibility, and runtime recovery remains necessary. Dedicated health
RPCs do not eliminate that race. `WatchServerMeta` is unsuitable as a disposable
probe because it registers the Gateway and affects instance counts.

This is channel-publication consistency, not atomic configuration publication
across resource kinds. Already applied callbacks are not retracted. Existing
[per-kind relist backoff](../../concurrency/intentional-design/relist-backoff-on-server-switch-intentional.md)
and [certificate refresh](../intentional-design/conf-sync-cert-watch-mtime-length-signature.md)
remain separate mechanisms.

The historical [watch endpoint timeout evidence](../../concurrency/review-evidence/conf-sync-watch-endpoint-timeout.md)
concerns stream response headers, not a complete unary response body; it cannot
replace the candidate probe's complete-response deadline.

## Verification and re-evaluation

The Gateway tests `invalid_controller_tls_name_fails_before_auto_ca_waits_for_certs`,
`file_tls_rejects_invalid_name_in_address_list`,
`startup_accepts_tls_dns_and_ip_endpoints`, and
`explicit_plaintext_accepts_uri_without_valid_tls_name` cover local startup
validation. Auto-CA checks both positions in a two-address list. Manual mTLS
checks the invalid entry's original index with usable credentials. Valid DNS,
IPv4 and bracketed IPv6 endpoints pass initialization. Peer certificate
verification still occurs during the handshake. The focused Gateway library run
passed all 39 tests, including the existing same-candidate credential retries.
Both wire tests, `conf_sync_failover` and `conf_sync_payload_client`, also passed.

The December 2026 handoff tests cover both sides of the serving boundary:

- Controller term-admission, stream forwarding and Kubernetes leadership tests
  cover retirement during admission or a blocked send, reacquisition, and the
  all-serve provider's continued eligibility.
- The Gateway wire test `conf_sync_failover` keeps A and B alive behind one
  listener that routes at TCP accept time. An initial fresh probe still lands
  on A and fails. After publication of B's channel, a barrier on B's first
  HTTPRoute List verifies the old route and cache readiness before permitting
  the new snapshot and Watch. The local client suite exercises concurrent TLS
  publication and candidate failure accounting.
- On 2026-12-01 the live [Kubernetes handoff test](../../../../edgion-tests/k8s/scripts/test_leader_handoff.py)
  ran both modes with two surviving Controllers, a single ClusterIP Service,
  mTLS and the original Gateway. In leader-only mode the old registration
  ended, the old HTTP redirect remained usable during a zero-endpoint interval,
  and the Gateway registered with B and served the changed redirect. In
  all-serve mode the original metadata session survived and the Gateway
  applied the route update from the same replica. A comparison run against the previous
  local test image timed out waiting for A to retire the original registration.

Historical verification on 2026-09-07:

- `cargo check -p edgion-gateway --lib`: passed at the implementation checkpoint.
- `cargo test -p edgion-gateway --lib conf_sync::conf_client:: -- --test-threads=1`:
  26 passed after the final test corrections. This includes local TLS failure,
  queued TLS reload after candidate commit, duplicate/stale commit rejection,
  cancellation while a real cache-client lock blocks publication, same-address
  generation replacement, single-address stability, and failed-lap accounting.
- `cargo test -p edgion-gateway --test conf_sync_failover`: passed again after the
  test-lock lint correction. One sequential wire test covers retained installation
  during candidate probing, non-serving rejection, reuse of the same TCP channel,
  runtime failover, a fresh meta session on the recovered original address, and
  an HTTP/2 response whose successful headers are followed by a stalled unary body.
- `cargo fmt --all`, `cargo check --workspace --all-targets`, and
  `cargo clippy --workspace --all-targets`: exit 0. Clippy reports pre-existing
  warnings; diagnostics on this change's added/modified Gateway lines were checked
  and none remain. The unchanged `start_watch_kinds` match still has its existing
  `manual_let_else` warning.
- Agent-doc validation, SSA force, metrics inventory, Pingora source policy,
  Gateway tracing boundary, and `git diff --check`: passed.
- Separate independent plan and code reviews approved the design and implementation;
  the code reviewer rechecked the final lint corrections. No commit or push.

The first queued-TLS unit run needed the test process's Rustls crypto provider to
be initialized; the corrected test passed. Production already initializes its
provider. Network tests simulate Controller serving eligibility, not real leader
election, and do not establish real remote mTLS or per-kind List/Watch coverage.
The TLS unit verifies local material reconstruction and serialized address choice.
Existing integration-test files were not modified. The full workspace test suite
was not run.

Re-evaluate when Controller serving eligibility changes, parallel recovery is
introduced, cache-client publication gains new waits or failure points, generation
ownership changes, or a new probe method gains registration/other side effects.

## Resolution references

- `conf-sync-rotation-transactional-address-selection` — fixed, 2026-09-07,
  following the user's candidate-probing decision.
- `CONF-SYNC-CLIENT-001` — original campaign investigation deferred this repair;
  that investigation's historical checks are not verification of this correction.
