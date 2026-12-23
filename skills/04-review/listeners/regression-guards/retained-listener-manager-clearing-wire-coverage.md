---
name: retained-listener-manager-clearing-wire-coverage
description: Use when reviewing retained listener route-manager clearing or its HTTP, gRPC, and TCP dynamic integration coverage.
knowledge_type: regression-guards
---

# Clearing removed routes and recovering bound listeners after in-place rejection

## Conclusion and scope

An existing listener proxy retains the per-listener route-manager `Arc` selected
at construction. Removing the manager from the global registry must publish an
empty route table to that old handle before it is dropped. The
`RetainedListenerHandles` dynamic scenario checks the routing consequence
through the original HTTP, gRPC, and TCP listeners after their Gateway and
Routes are removed. It also checks that recreating the same `ListenerKey`
populates new registry entries while the original listener still cannot reach
the backend.

## Rationale and evidence

`runtime/server/listener_builder.rs` passes manager handles to the serving
proxies. HTTP and gRPC managers clear removed handles in their full stale and
partial orphan sweeps. TCP uses the shared `routes/l4_rebuild.rs` helpers
and explicitly detaches a retired binding before rebuilding any stale bucket.
Their unit tests retain the old `Arc` and cover both sweep branches. The
cross-process scenario in
`edgion-tests/src/client/dynamic/scenarios/retained_listener_handles.rs`
starts with successful backend traffic, deletes the Gateway and Routes, polls
configuration publication and routing outcomes, and then recreates the same
keys. Its store-stat comparisons show that the new registry entries contain
routes while the original listeners remain unable to reach their backends;
they do not directly inspect the old manager handles.

The exact `-r Gateway -i RetainedListenerHandles` runner selection originally
sent this dynamic ID to the ordinary Gateway suite, which returned `Unknown
suite`. `run_integration.sh` now invokes `test_client -g --dynamic-scenario
RetainedListenerHandles` for that item. Cleanup uses `delete_all` to attempt
both Gateways and all three Routes independently, accepting a 404 for an
already absent resource. It preserves scenario and cleanup failures.

## In-place rejection and correction

The [Gateway projection](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/gateway.rs)
can lose every listener while the same object remains present. Previously
both L4 sweeps could remove the proxy's only publication target when the
last route reference left. A later healthy table belonged to a different Arc.

Only [startup](../../../../edgion-gateway/src/runtime/server/base.rs)
registers a service. The [binding](../../../../edgion-gateway/src/runtime/store/binding.rs)
can suspend when its sole owner loses its projection with one current
`spec.currentStatus.conditions` entry for `Accepted=False`. The same key,
UID, class and compatible bind can resume. Conflicted declarations may
establish a continuous handoff. An unrelated pending-only declaration cannot
bridge an ownership gap or displace the sole rejected owner on an exclusive
or shared socket. Previously the presence of any declaration bypassed
the missing-projection check, or a pending peer in the previous snapshot
made the owner appear non-exclusive. Check both generations for competing
declarations, including established shared owners whose admission is pending.
Exclude unproven pending peers when selecting a sole shared owner as well.
Keep the same rejection, UID, class, bind and reset
requirements. An empty table permits recovery without granting the peer
permission to forward. Ambiguous or incompatible eligible owners leave the
retained service closed. An observed reset or UID change of the last owner
breaks continuity. UID-less replacement with no observed lifetime change
cannot be distinguished from an update.

[Gateway batches](../../../../edgion-gateway/src/runtime/handler.rs) and both
TCPRoute sweeps share the registry writer lock. Suspended keys cannot
authorize a route. A stale route may count as a candidate while selection
is empty. Actual removal clears the proxy before same-key reuse. Registration
never bypasses PROXY admission, exact listener attachment or the per-connection
comparison with the bound EGC name. Changing target requires restoring the
original reference or rolling the Gateway. Reconsider if physical sockets
become dynamically replaceable, lifetime signals change, or the Controller
changes its rejection projection.

The listener inventory carries the startup binding identities for HTTP(S),
TCP, TLS and UDP. Each non-TCP family detaches under its own rebuild lock
before the next inventory is published. HTTP and gRPC preserve their separate
weak identity checks. Preserve their managers across H2 annotation changes.
Comparing the full HTTP declaration would detach the healthy sibling on
32003 during `SharedHttpPolicyAdmission`. The controller still arbitrates
the declared H2 policy. Only a restart changes the bound transport. A
redirect cannot reuse the original route manager. The Gateway Handler test
`startup_bindings_survive_rejection_but_not_replacement` exercises rejection
and replacement across these families, including a UDP route arriving before
and after repair. Binding counters and keys are in `listener_gateway_info`.

When a shared class or EGC disappears, multiple established HTTP(S) or
TLS owners may await admission together. Remember only names that already
proved continuity and are still pending. Recheck UID, class, bind and mode
at every transition. A new pending-only claimant cannot replace the last
owner, even if it becomes eligible in the same batch. Every admitted owner
must match the physical service. A pending application owner cannot authorize
a redirect-only peer on its proxy. The shared web regression covers both
survivors and the incompatible takeover. Startup rejects distinct admitted
TLS modes on the same socket.

## Transient bind aliases

An inherited address and an explicit IPv4 wildcard can produce the same
`ListenerKey` in separate [Controller bind groups](listener-protocol-compatibility.md).
For an already bound HTTP, HTTPS or TLS routing service, admitting that peer used to
retire the entire key. After peer removal, HTTP and gRPC requests through
the original proxy still failed the manager identity checks in
[`HttpListenerPublication`](../../../../edgion-gateway/src/plugins/publication/views.rs).

After proving continuity, `ListenerBinding::reconcile` checks every admitted
service mode. For a bind-only mismatch, `ListenerGatewayInfoSnapshot::withhold`
removes the key from both live indices. HTTP and gRPC keep the declared
managers with empty tables. TLS excludes withheld routes from both rebuild
paths. The Gateway handler also filters incompatible binds from full and
incremental `GatewayInput` listener projections. Keep the compatible owner
in the [policy index](../../plugin-runtime/regression-guards/scoped-policy-runtime-publication.md).
On recovery, a route table can be republished before the Gateway deletion
reaches that index. A cached Route for the alias must have no matching owner
in that intermediate publication. Removing the alias restores routing through
the original handles.
Losing the last continuing owner still retires them. The physical socket
remains bound. Deriving policy eligibility from the live registration used to
discard the address constraint at retirement. A full list or alias replay
then admitted a peer that a deletion-only update had kept out.
`RegisteredListeners` excludes redirect-only services, which have no route
target. It shares the startup bind addresses and inherited markers
across snapshots independently of its active route targets. With only the
incompatible peer left, the logical declaration can remain in the inventory,
but the published policy has no owner. Fresh connections see `Unavailable`
until restart or a compatible policy publication. No later policy reconnects
a retired route manager. Existing connections retain their admission.

The initial Gateway list can already contain an admitted alias whose class
disappears before service selection. Skipping the class alone left the old
policy input intact through a deletion-only update. Filter preloaded inputs
using the captured startup sources and `admits_bind` in the same publication
as the selected EGC targets. Preserve startup overlap
checks, redirect and TLS mode boundaries, and [PROXY admission](../../../01-architecture/02-gateway/inbound-proxy-policy-isolation.md).
Recheck this guard if logical keys, admission grouping or table publication change.

## Alternatives and limits

Controller requeues and Gateway configuration streams can interleave, so the
wire scenario cannot force the full stale sweep or partial orphan sweep.
Each kind arrives on its own stream, so an HTTPRoute delete can be applied
before its Gateway delete. The partial update then keeps the still-declared
listener entries, and only the later full listener rebuild retires them. With
several hundred cached routes that rebuild takes hundreds of milliseconds,
after publication and routing already report the route gone. The scenario
therefore checks store stats on every poll of each generation, for both the
removal (one generation below the initial stats) and the recreation, rather
than sampling the removal stats once. A 2026-11-06 full run that sampled once
failed with only the HTTP `listener_count` unchanged; the gateway log showed
the HTTPRoute delete at `.660`, the Gateway delete at `.669`, and the full HTTP
rebuild reporting `removed_stale_listeners=3` about 0.6 s later. This was a
test sampling race, not a registry leak. A real leak still fails at the
20-second deadline.
Retained-handle unit tests cover those exact branches. TLS and UDP have no
separate wire case for this regression: TLS adds independent certificate and
SNI selection, while an established UDP session keeps its selected upstream;
the relevant deletion effect is on new sessions. The scenario does not claim
that an original listener resumes routing after Gateway recreation. That
workflow remains outside the [supported lifecycle](../intentional-design/gateway-recreation-requires-restart.md).

## Verification and re-evaluation

The shared recovery regression observed zero of three retained bindings
before correction. Check both peer arrival orders and correction while the
peer remains pending. The startup regression
`startup_filters_preloaded_alias_when_its_class_disappears` initially found
the skipped alias in the published index. It models the two cache snapshots
explicitly and checks both wildcard directions before and after full replay.
Recheck if startup readiness or the order of listener registration changes.

After the follow-up fixes on 2026-12-23, all 132 selected Gateway tests
passed. On macOS, `SharedHttpPolicyAdmission` observed HTTP withdrawal
and recovery on 32003 while the peer stayed pending. `RetainedListenerHandles`
and the inbound PROXY protocol policy lifecycle script also passed.
Both dynamic scenarios passed their final cache residue checks. The
GatewayClass timing case uses controlled snapshots in the unit test.

For bind retirement, compare both wildcard directions, full and incremental
removal, and peer replay in the handler test below. Check the policy index,
connection filter and original manager identities separately. The dynamic
scenario also probes fresh HTTP connections after original-owner removal
and alias republication. For TCP, `pending_peer_cannot_break_tcp_recovery_or_inherit_the_socket`
covers both arrival orders and last-route removal. `SharedHttpPolicyAdmission`
adds a pending peer on the rejected socket with and without an existing route.
Recheck if pending admission changes or a socket can be replaced at runtime.

Earlier on 2026-12-23 the handler assertion first found the incompatible alias
in the HTTP policy index after a full list. The TCP test separately observed
zero remaining bindings instead of one with the pending peer. After the
corrections, all 131 selected Gateway handler, startup, inbound PROXY, TCP
manager and plugin publication tests passed. The local macOS
`SharedHttpPolicyAdmission` run passed both TCP echo recovery cases.
`RetainedListenerHandles` passed with a separate HTTP pool for recovery
and deletion. It checked 404 on the retained connection and rejection of
fresh connections after owner removal and alias republication. Both runs
passed the cache residue check. These tests do not exercise startup with
an independently changing GatewayClass.

### Earlier verification before alias retirement and pending-peer coverage

The [Gateway handler regression](../../../../edgion-gateway/tests/unit/runtime/handler_test.rs)
`bind_alias_withholds_routes_without_retiring_continuous_web_and_tls_managers`
observed zero of three bindings retained before the fix. It checks both bind
directions, full and incremental updates, manager identity and original-owner
removal. The alias phase of `RetainedListenerHandles` probes HTTP and gRPC
before, during and after the conflict while TCP remains available.
On 2026-12-23 all 119 targeted handler, startup, PROXY and publication tests
passed. The macOS dynamic run passed including cache residue after limiting
`Connection: close` to the alias phase. Recovery opens a fresh connection,
then the separate Gateway deletion probe can still check 404 on that
established connection. New connections after actual deletion can be
rejected before HTTP. Alias coverage for HTTPS and TLS is unit-only.

The CG1 [dynamic scenario](../../../../edgion-tests/src/client/dynamic/scenarios/shared_http_policy_admission.rs)
reproduced connection reset on the old Gateway after 99 attempts in
`tcp_restored` on port 32011. Residue validation passed even on this failing
run. The [manager tests](../../../../edgion-gateway/tests/unit/routes/tcp/routes_mgr_test.rs)
passed with both withdrawal orders, delayed route creation, retained Arc
identity, startup races, ownership gaps, wildcard aliases and old unit release.

On 2026-12-21 the macOS `SharedHttpPolicyAdmission` and
`RetainedListenerHandles` runs passed on rebuilt binaries, including both
final residue checks. Port 32011 resumed echo after correction with an existing
route and with a route added later. Port 31988 lost its binding on removal
and remained detached after recreation. The latter targeted suite and its
exact base and HTTPRoute/Basic dependencies use only 127.0.0.1, so the runner
no longer requires unrelated loopback aliases for that selection. Wider
selections retain their preflight.

On 2026-12-23 extending binding reconciliation to HTTP reproduced a 404 on
the healthy sibling at port 32003 in the H2 rejection phase and after restore.
Keeping H2 transport fixed and retaining the application proxy corrected both
phases. Both dynamic scenarios passed again with their final residue checks.
The Kubernetes runner regression used its local fixture environment.

The [controlled-peer TCP test](../../../../edgion-gateway/tests/conf_sync_tcp_continuity.rs)
also passed with a same-class retarget, an unavailable target, restoration
and a same-name loopback policy change. It constructs the proxy directly.
The two dynamic scenarios above exercise full startup registration.

On macOS, after rebuilding `test_client` and `cache_residue`, the targeted
`run_integration.sh --no-prepare -r Gateway -i RetainedListenerHandles` run
passed the dynamic scenario and final cache-residue gate on 2026-09-23.
Workspace format, check, clippy, agent-doc, SSA, metrics inventory, Pingora
source policy, and Gateway API contract checks passed locally. Independent
read-only review found no regression in the runner or cleanup changes.

Linux CI did not execute this shared-topology scenario; the user explicitly
chose to close the task without that result. Re-evaluate the coverage if the
listener ownership model, manager removal order, integration runner dispatch,
or Linux CI execution contract changes. A Linux-only failure remains
unverified by the macOS result.

## Resolution references

- `CAND-R1` / `CAND-C-1` — keep a sole shared owner across rejection
  alongside a never-admitted peer.
- `CAND-A-1` — filter aliases preloaded before startup binding registration.

- `listener-bind-retirement-leaves-stale-alias-policy` — keep the startup
  bind restriction after retirement, including on full sync and replay.
- `listener-pending-peer-breaks-tcp-recovery` — preserve an exclusive
  owner's recovery through pending-only declarations.

- `listener-bind-alias-retires-healthy-http-manager` — preserve continuous
  startup bindings during a transient bind alias.
- `route-manager-retained-listener-handle-integration` — cross-process coverage
  added; macOS targeted run passed; Linux CI verification waived for closure
  on 2026-09-23.
