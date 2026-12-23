# Shared HTTP policy admission

On HTTP 32003, B is the only admitted owner alongside a pending Gateway
whose class references a missing config. Reject B in place and check that
fresh connections close. Correct B while the peer remains pending and
require HTTP 200 on the original listener without a process restart.

Before checking shared traffic, the scenario removes any duplicate left
by an interrupted run and waits for its absence in the published view.
At entry and exit, the scenario restores Gateway A, Gateway B and the
echo TCPRoute separately from their bootstrap files. If one write fails,
it still attempts the others and reports all failures.

An extra Gateway duplicates B's rejected HTTP hostname. Both duplicates must
report a conflict. Removing the extra declaration returns B to policy rejection
while A continues serving. During both TCP withdrawal cycles on 32011, a peer
awaiting a missing config appears and leaves. It must neither serve traffic
nor prevent the original listener from echoing after correction.

The shared topology starts two compatible Gateways from different GatewayClasses on one HTTP listener and a healthy sibling listener. The scenario changes B to an incompatible H2 declaration, checks partial rejection and traffic withdrawal, restores B, then deletes blocker A and checks dependency-driven recovery. B's ordinary Route remains accepted with both parsed attachments throughout; traffic exclusion is enforced by listener matching. All phases restore the initial configuration on success and failure.

Before the H2 update, the scenario adds TCP and UDP on B's shared HTTP port. B's HTTP listener with a hostname and its TCP listener must report `ProtocolConflict` with `Accepted=False` and `Programmed=False`, while UDP remains admitted. A's HTTP traffic and B's healthy sibling stay available. Restoring B removes the temporary listeners and recovers its shared HTTP traffic.

HTTP probes verify logical admission on already-bound services. The UDP check covers published status only. The scenario does not require a new socket or a physical H2 policy change at runtime.

On a separate TCP port, A's `z-shared-tcp` echoes the probe while B's earlier-sorting `a-shared-tcp` points to the HTTP server. B starts with an overlapping HTTP listener so A owns the socket regardless of bootstrap order. Removing the overlap changes B's conflict from `ProtocolConflict` to `ListenerConflict`. Both listeners must close fresh connections while both TCPRoutes stay attached and accepted. Deleting A lets B serve HTTP 200 on that socket without editing its route. Restoring the original Gateways must restore the echo.

Before removing the overlap, the scenario checks `edgion-default/multi-shared-tcp`. Its two accepted parents resolve to B's shared TCP port and A's other TCP port. A's namespace selector excludes it from A's shared port. Deleting the echo route must close new connections on the shared port. Allowing all namespaces on A's shared listener must add that exact attachment and return HTTP 200. Restoring the selector must withdraw both the attachment and forwarding. A's other port must return HTTP 200 throughout these transitions.

The locally conflicted listeners on `shared-policy-other-overlap` keep the other TCP port declared while A is deleted. They cannot serve traffic. Removing the last declaration would retire the socket's route manager and require a Gateway restart before reuse.

Bootstrap also declares HTTPS with an absent certificate Secret and a competing HTTP listener whose allowed route kind is invalid. Both start unprogrammed. HTTPS must retain the recovery socket regardless of input order. The scenario generates and creates only that Secret, requires same-port HTTPS recovery, and removes the temporary Secret for repeatability. The Kubernetes runner requires unchanged Gateway Pod identity and container restart count across the scenario; local runs retain their Gateway PID comparison.

Startup reference validation exempts only this Gateway's exact missing certificate reference for this suite. Resource synchronization, all other missing references, and the scenario's explicit absence checks remain enforced.

`shared-policy-unusable` references an absent EGC and declares an incompatible policy on the same HTTP key. Its TCP listener on 32009 also has a valid attachment to `a-pending-tcp`, which sorts ahead of both same-namespace routes and points to HTTP. While shared admission is pending, the usable HTTP listeners must keep serving and the TCP probe must still reach A's echo backend. With the echo route removed, the pending route must leave new connections unmatched.

`shared-policy-tcp-recovery` owns port 32011 alone, with inbound PROXY disabled and no TCPRoute. Changing only `allowedRoutes.kinds` from TCPRoute to TLSRoute must yield `Programmed=False`, `Conflicted=False` and `InvalidRouteKinds`. Fresh connections must close without data. After the original kind is restored, adding a TCPRoute must return the echo on the original socket without recreating the Gateway or restarting the process. Cleanup removes the route and verifies the initial state.

On the same port, adding `spec.infrastructure.labels.team: web` must produce Gateway `Accepted=False`, withdraw the listener projection and the TCPRoute attachments, and close fresh connections without data. Removing the entire `infrastructure` field must restore echo without editing the route. Repeat with no route during rejection and correction, then add the route and require a different echo payload. Both cycles check the Gateway UID when present and run under the same process restart guard.
