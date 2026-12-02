# Kubernetes leader handoff for an already-serving Gateway

## Contract and scope

In Kubernetes `leader-only` mode the leader Service can keep its address while
its serving backend moves from A to B. A and its TCP connection may stay alive
throughout. An already-synchronized Gateway must keep forwarding with applied
configuration, establish a new synchronization transport without operator action,
and converge on B's published configuration for the kinds already subscribed
by this Gateway and supported by both replicas. B generates its own server ID.
That ID identifies the source once observed; it cannot be discovered by polling
the withdrawn provider in A.

This contract covers configuration synchronization between a Controller and a
Gateway. A serving epoch is the lifetime of one published configuration service.
A channel generation is the Gateway's locally installed transport and its
cancellation token. A gRPC stream is one RPC on that transport. Ending a stream
alone does not force a Service to select another backend. No change to the wire
protocol, operator configuration, Service selector or proxied connections is
required.

## Why reuse the etcd handoff

The etcd election already gives the gRPC server a replaceable term token.
Each stream captures a token and exits when the old leader cancels it. The
Gateway already treats an established metadata stream ending cleanly as a
reason to seek a serving Controller. In Kubernetes leader-only mode, bind this
signal to the serving epoch supervised by the existing leadership watcher.
The etcd election publishes its new token on campaign victory and cancels it
on demotion. Kubernetes installs the resource epoch's token after withdrawing
any previous provider and before publishing the new provider. Admission must
see the same token as the selected serving epoch. An old
leader that has observed loss must reject new probes even if descendant cleanup
is pending. All-serve replicas keep serving across leadership changes and use
their existing process-scoped stream behavior.

Two deployment details determine the client behavior. With explicit Controller
addresses the existing failover logic can probe a different address. With one
Kubernetes Service, only a new transport gives the Service another backend
selection opportunity. Reuse the same candidate probe and publication path in
both cases. An ID-change event remains useful when the same process can see
the succeeding server. Waiting for B's ID at A would leave recovery dependent
on a notification A cannot send. Closing the process listener or every inbound
TCP connection would add collateral disruption; periodically recycling healthy
connections would add steady-state churn.

## State transitions and ownership

| Event | Controller responsibility | Gateway responsibility |
|---|---|---|
| A ready, initial sync complete | Serve List, Watch and metadata from the current epoch | Forward with applied per-kind configuration |
| A observes demotion | Retire the leader-only epoch, end its Watch and WatchServerMeta streams, withdraw service eligibility before waiting for resource cleanup | Treat loss of the established metadata session as a recovery trigger, including when only one address is configured |
| No eligible backend yet | A withdrawn provider rejects new synchronization RPCs | Keep traffic and existing caches live; probe the configured address on a fresh transport, with backoff |
| B ready and reachable | Serve a full snapshot for each supported kind, its own server ID and subsequent changes | Probe using GetServerInfo and install the exact successful channel for metadata and every resource subscription |
| New transport installed | Deliver B's metadata and resource snapshots | Register on B, relist and resume Watch per kind; replace the applied state as each valid snapshot arrives |
| Later Lease transfer in all-serve mode | Continue the replica's serving epoch and subscriptions while its leader-only duties change | Keep following the same serving replica |

## Implementation constraints

1. Bind each admitted stream to the serving term it actually read. A rapid
   demotion and reacquisition must never attach an old stream to the successor's
   token. A cancelled term must be observable even if cancellation happened
   before the stream task started. Keep the process shutdown signal effective.
   A blocked outgoing send must not keep the retired forwarding task registered
   indefinitely. Previously queued frames can drain under transport flow control.
2. Use the existing leadership watcher and stream cancellation mechanism.
   Do not terminate the Controller process or close the entire listener. The
   Gateway releases the old channel after replacing it. Closing other RPCs or
   pooled transports globally would affect unrelated callers.
3. Route established-session recovery through the existing channel manager.
   A fresh dial to the same address is required even if there is still a
   healthy connection to the old Pod. If it reaches a non-serving A, retry
   with another fresh channel. If A legitimately regains leadership, it can
   serve again. TCP reachability alone does not qualify a candidate.
4. Retain bounded probe deadlines and retry backoff, including repeated
   info-success/meta-failure. Do not run network probes under the publication
   lock. A stale probe racing another successful channel publication
   must not overwrite the newer transport. Install cache
   clients before cancelling their old generation. Preserve existing bootstrap
   behavior, multi-address selection and same-process server-ID notifications.
   Candidates use the same validated dial credentials as installed channels.
5. Disconnection, probe failure and channel replacement alone must never
   clear applied routes or mark a synchronized cache empty. Preserve per-kind
   List-before-Watch and its current generation checks. A successful empty
   snapshot from the new source is authoritative. Cross-kind atomic snapshots,
   startup without configuration, malformed payload policy, and unrelated
   FS/etcd store retirement are outside this change.
6. Recovery assumes the new leader becomes ready, the Service routes new
   connections to it, and the Gateway can validate and reach it. The live
   convergence case assumes responsive RPCs and a Gateway reading its streams.
   Changes to advertised kind sets and independently stalled unary bodies or
   resource Watch handshakes have separate recovery boundaries. Retain normal
   transport security, failure visibility and deadline semantics. There is no
   fixed production handoff deadline when any of these prerequisites is absent.

## Verification and review

- **Controller boundary.** Exercise resource and metadata streams across
  retirement, including a blocked sender and admission racing term replacement.
  Verify an all-serve Lease change preserves its existing serving epoch.
- **Transport boundary.** Pin established TCP connections to A and change only
  the target for new accepts. After A ends its metadata session, send at least
  one fresh probe to a non-serving A and a later probe to B. Assert a different
  connection carried the new RPCs and the successful channel was installed.
  Cover the existing multi-address and TLS publication race guards.
- **Cache publication boundary.** Seed a real route in the Gateway cache. On
  B, allow the candidate probe and new metadata session to succeed but hold
  the first HTTPRoute List response behind a bounded test barrier. Observe the
  original route and ready cache after that List reaches B, then release the
  changed snapshot and verify replacement. This exercises the interval after
  transport installation and before the first applicable new snapshot.
- **Live leader-only acceptance.** Use two live Controllers, one leader Service,
  one already-synced Gateway and a route with distinguishable responses. Record
  Pod UIDs and restart counts (or stable process identities for host binaries)
  before transfer. Verify withdrawal on A, the new Lease holder on B and that
  the same processes survived. Induce Lease loss without killing A or closing
  the client connection. Observe traffic using the old route after A withdraws
  and before B can serve the Gateway. After B is ready, change the route,
  confirm B's server ID on the original Gateway and verify actual HTTP forwarding
  changes within a bounded test deadline. Also verify the Gateway's active
  metadata registration on B or a corresponding metadata event: the Gateway's
  server-info endpoint can learn the new ID from a resource List alone.
- **Live all-serve control.** Keep the original replica serving across the same
  leadership transition. Confirm continuity of the subscription and receipt of
  a later route update on that replica. Assert the original metadata registration
  stayed open using session start/end records or per-connection evidence;
  the same server ID can also be seen after an unintended reconnect.
  Use isolated test-owned resources and
  clean up after failure as well as success.
- **Independent gates.** First review this specification against current code,
  the HA contract and observable acceptance. Then review the implementation
  for lifetime and concurrency errors. Finally review the corrected diff,
  actual test evidence and documentation. Record skipped or blocked checks
  explicitly and keep the finding open until the required checks pass.

See the [Kubernetes HA modes](../01-controller/03-config-center/02-kubernetes/01-ha-mode.md)
and [Gateway channel publication](02-gateway-side.md) for the surrounding contracts.
