# Inbound PROXY policy isolation

The Gateway binds its sockets when it builds Pingora services. Every TCP
service also has an Edgion admission filter that runs before connection
accounting, stream plugins and PROXY header decoding. This filter is the
enforcement point for withdrawing permission to accept **new** connections.
Withdrawal takes effect at the entry check. A connection that passed that check
can still receive its permit if a pending stream plugin allows it after
withdrawal. Subsequent attempts on the blocked listener are rejected at entry.

## Resolving a snapshot

Use the same scoped Gateway snapshot, listener keys and policy declarations
for startup, full relists and incremental updates. Fold contributions from all
owners of a key. Different declarations or an explicitly invalid contribution
block that key regardless of traversal order. A missing or revoked trust
reference blocks the selected TCP listeners. If the selection cannot be
established, block the Gateway's TCP listeners conservatively. In particular,
the Controller replaces the whole resolved declaration on a shared conflict:
the conflict names alone cannot recover the trust policy of its other ports.
UDP has no inbound PROXY admission gate.

Resolve each TCP bind using the Gateway-local IP or the process bind default.
Isolate any socket whose actual endpoint overlaps a blocked declaration, even
when protocol names or logical keys differ. Compare against both current
declarations and frozen sockets that the process still owns. Use the same
wildcard, IPv4-mapped IPv6 and dual-stack rules as startup bind validation.
Independent specific addresses on the same port can continue to serve.

Freeze the actual bind with the Gateway key from the selected service context
and the Gateway keys of constructible candidates deduplicated on that endpoint.
At freeze, the latest snapshot must still associate the primary Gateway with
the selected bind. At publication, use the primary Gateway's current bind
whenever it still declares the listener key. If it leaves the key, a startup
co-owner still declaring the frozen bind can establish continuity. A listener
section rename preserves continuity because the local bind belongs to the Gateway.
A topology mismatch with either the installed or prospective valid policy
enabled triggers the existing fatal transition before publishing any replacement.

| State | Startup | Running Gateway |
|---|---|---|
| Valid, compatible declarations | Prepare the parser and bind normally | Continue accepting |
| Invalid policy or conflicting declarations | Skip every candidate for the blocked key | Reject new connections on the blocked key before PROXY parsing |
| Repaired policy | A key skipped at startup needs a rolling restart to bind | Publish the repaired policy before reopening its bound listener |
| Valid change of mode or trusted CIDRs | Install the initial effective policy | Publish the new policy to the same retained TCP endpoint |

## Publication and failure boundaries

Arm the per-listener gate before publishing a withdrawal. Release it only
after the route, TLS and plugin updates complete. Capture the gate once when
constructing the connection filter. Admission needs only atomic reads and
performs no key lookup or configuration locking.

Each TCP handshake reads the published parser policy once, after the connection
filter and before TLS. Disabled passes through untouched. Required consumes a
valid PROXY header. TrustedSources inspects for an optional header only for a
matching transport peer. Removing a trusted CIDR takes effect at the next
decision after publication. An already decided handshake or established stream
keeps its original interpretation. During invalid-policy isolation, a connection
already past the admission check can finish with the last published valid policy.

Startup must check its input against the handler's latest policy snapshot,
including which keys are blocked. A skipped key has no live socket and a later
repair cannot bind it. Keep the existing fail-closed checks for malformed
internal Ready transport, inconsistent startup snapshots and incompatible
topology changes. A separate blocked key must never mask an incompatible change
on another key. An isolated listener does not change process readiness.

## Acceptance

- Start with one invalid listener and verify another listener serves traffic.
- Withdraw a live trust reference. Verify the affected listener rejects new
  connections, the independent listener serves requests and the PID stays ready.
- Restore the bound listener's original trust declaration and verify service
  resumes. A repair to a startup-skipped key requires restarting the Gateway.
- Cover shared keys, overlapping binds, ambiguous selections, startup races, valid transitions
  and admission ordering with focused tests.
