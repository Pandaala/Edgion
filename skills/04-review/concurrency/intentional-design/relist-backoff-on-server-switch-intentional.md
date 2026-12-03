---
name: relist-backoff-on-server-switch-intentional
description: Review per-kind Watch retry backoff and delayed relist when a dispatched Watch overlaps channel replacement.
knowledge_type: intentional-design
---

# Per-kind Watch retry timing on Controller changes

## Ordinary Watch retries

In `ClientCache::start_watch`, a successful List resets the retry delay to two
seconds. A Watch setup error, end of stream, gRPC error, server reload signal or
change in the server ID normally leads to that delay plus 0 to 2999 ms of jitter
before the next List. Each subscribed kind on each Gateway retries independently.
Keeping jitter spreads the load when many subscriptions receive the same signal.
The decisions for `conf-sync-F004` and `conf-sync-F015` (2026-05-28) retained
that policy for server signals and ordinary failures. Skipping the delay for
all signals, or shortening it to a small fixed delay, would synchronize retries.

Local channel replacement has a separate notification. When a pending List or
an established Watch observes its generation's cancellation, the loop skips
backoff and relists. Cancellation of the generation observed during retry sleep
also wakes the loop. See the [per-kind loop](../../../../edgion-gateway/src/conf_sync/cache_client/event_dispatch.rs)
and [channel publication order](../../conf-sync/regression-guards/transactional-controller-channel-selection.md).

## Replacement while waiting for Watch headers

For `conf-sync-06-cancel-retired-watch-handshake`, the maintainer accepted a
delay in picking up new configuration during infrequent handoffs (2026-12-03).
After a successful List on A, a kind may already have dispatched its Watch on A
when the Gateway installs B. Publication replaces the per-kind client handles
and cancels A's generation. The pending Watch still awaits its response headers.

If A withholds the headers, the remainder of the production endpoint's 10-second
header timeout bounds this wait. On error the loop can take the ordinary retry
delay using B's live token. Its next iteration clones the installed client and
performs List on B, assuming B remains installed. If A returns successful headers
instead, the stream loop observes the cancelled token even when the stream is
idle. The cached snapshot continues to serve during the handoff. Convergence
depends on B subsequently serving a successful List.

The proposed alternative was to observe A's cancellation during the handshake
and relist immediately. The maintainer chose to retain the current behavior
because the extra delay on an infrequent switch is acceptable. The timeout
covers a dispatched RPC awaiting headers. Channel readiness can precede that
timer, and the complete handoff has no fixed deadline.

## Evidence and re-evaluation

The handshake conclusion comes from inspecting the [Gateway startup timeout](../../../../edgion-gateway/src/cli/mod.rs),
the [endpoint construction](../../../../edgion-gateway/src/conf_sync/conf_client/grpc_client.rs),
tonic 0.14.9's `GrpcTimeout::call`, and the per-kind loop. The
[transport timeout evidence](../review-evidence/conf-sync-watch-endpoint-timeout.md)
distinguishes the header timeout from an idle Watch. The existing
[backoff unit test](../../../../edgion-gateway/tests/unit/conf_sync/cache_client/event_dispatch_test.rs)
checks the retry decision given a cancellation flag. It does not exercise a
handoff while Watch headers are pending.

Revisit the handshake decision if a dispatched Watch can wait for headers
indefinitely, a healthy installed B is never retried, handoffs become frequent,
or operators need a tighter convergence deadline. Revisit the ordinary retry
policy if measured relist delay dominates convergence, the Gateway multiplexes
kinds, or the Controller provides its own retry scheduling.
