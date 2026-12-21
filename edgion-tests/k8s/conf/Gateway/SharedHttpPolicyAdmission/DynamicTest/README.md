# Shared HTTP policy admission

The shared topology starts two compatible Gateways from different GatewayClasses on one HTTP listener and a healthy sibling listener. The scenario changes B to an incompatible H2 declaration, checks partial rejection and traffic withdrawal, restores B, then deletes blocker A and checks dependency-driven recovery. B's ordinary Route remains accepted with both parsed attachments throughout; traffic exclusion is enforced by listener matching. All phases restore the initial configuration on success and failure.

Before the H2 update, the scenario adds TCP and UDP on B's shared HTTP port. B's HTTP listener with a hostname and its TCP listener must report `ProtocolConflict` with `Accepted=False` and `Programmed=False`, while UDP remains admitted. A's HTTP traffic and B's healthy sibling stay available. Restoring B removes the temporary listeners and recovers its shared HTTP traffic.

HTTP probes verify logical admission on already-bound services. The UDP check covers published status only. The scenario does not require a new socket or a physical H2 policy change at runtime.

On a separate TCP port, A's `z-shared-tcp` echoes the probe while B's earlier-sorting `a-shared-tcp` forwards it to the HTTP server. B starts with an overlapping HTTP listener so A owns the socket regardless of bootstrap order. Removing the overlap changes B's conflict from `ProtocolConflict` to `ListenerConflict`. Both TCPRoutes must stay attached and accepted, and fresh connections must still echo. Deleting A lets B serve HTTP 200 on that socket without editing its route. Restoring the original Gateways must restore the echo.

Bootstrap also declares HTTPS with an absent certificate Secret and a competing HTTP listener whose allowed route kind is invalid. Both start unprogrammed. HTTPS must retain the recovery socket regardless of input order. The scenario generates and creates only that Secret, requires same-port HTTPS recovery, and removes the temporary Secret for repeatability. The Kubernetes runner requires unchanged Gateway Pod identity and container restart count across the scenario; local runs retain their Gateway PID comparison.

Startup reference validation exempts only this Gateway's exact missing certificate reference for this suite. Resource synchronization, all other missing references, and the scenario's explicit absence checks remain enforced.

An additional Gateway references an absent EGC and declares an incompatible policy on the same HTTP key. It must not block the usable cross-class owners.
