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
RetainedListenerHandles` for that item. If a scenario failure occurs during
removal or recreation, cleanup reapplies the initial fixtures before deleting
them so a prior delete does not turn the cleanup into a misleading 404.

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
bridge an ownership gap. Ambiguous or incompatible eligible owners leave the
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

- `route-manager-retained-listener-handle-integration` — cross-process coverage
  added; macOS targeted run passed; Linux CI verification waived for closure
  on 2026-09-23.
