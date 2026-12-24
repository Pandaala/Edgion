---
name: http01-challenge-readiness
description: Review ACME challenge publication, self-checks, explicit delay and activation.
knowledge_type: regression-guards
---

# HTTP-01 challenge readiness

## Conclusion and scope

For `ctrl-svc-03`, the Controller previously waited five seconds after publishing
`status.activeChallenges`. A delayed Gateway could still miss the token when
the CA queried it. The [serving contract](acme-http01-gatewayref-serving-ownership.md)
checks domain, listener ownership and expiry on the Gateway. A successful status
write alone cannot establish that a Gateway can serve the key authorization.

## Rationale and evidence

In `services/acme/service.rs`, `execute_http01_flow` prepares pending authorizations
and `with_http01_challenges` publishes them before polling the CA operation.
Already valid authorizations need no probes. The ACME attempt owns this wait,
outside the per-kind worker. [RFC 8555 section 8.2](https://www.rfc-editor.org/rfc/rfc8555#section-8.2)
recommends waiting until validation is likely to succeed. The timing and sampling
policy below are Edgion choices.

- By default `readiness.rs` checks requested DNS names only, with a single
  base64url token segment, system DNS through the shared egress resolver,
  private addresses blocked, no proxy or redirects, and fresh connections.
  Match status 200 and the entire expected body incrementally. Do not put
  token-bearing URLs, transport errors or bodies into status or logs.
- Require three consecutive successful rounds across all pending challenges,
  two seconds apart. Limit each request to five seconds, concurrency to eight
  per order and polling to two minutes. Only requests and intervals count.
  Authority checks can wait through transient Lease or source failures without
  losing the order or resetting the remaining HTTP budget. Failure never falls
  back to a delay.
- Explicit `spec.challenge.waitInsteadOfSelfCheck` skips probing. The shared
  parser accepts GEP-2257 delays shorter than the ten-minute token lifetime,
  including zero. Use this when the Controller cannot reach the public endpoint.
- Both paths observe cancellation. Each activation rechecks the
  [attempt fence](acme-scheduler-fencing-recovery.md) and exclusive expiry.
  Failures before the first activation request attempt guarded cleanup.
  If activation fails after any notification may have reached the CA, leave
  the published response set in place. The CA can still be validating an
  earlier domain or a request whose response was lost. Gateway expiry and
  serving authority still apply, and a successor can replace the set.
  Order completion uses guarded cleanup. A retired attempt cannot clear a
  successor's tokens. A failed self-check still consumes the reserved attempt.
- Fixing an invalid delay must allow the new generation to issue. The scheduler
  uses current-generation conditions for eligibility, so the preceding
  generation's validation message in `lastFailureReason` cannot block recovery.

## Alternatives and limits

A Controller probe samples one network view. It cannot certify all replicas or
external reachability. A delay accepts the risk of early activation. The
[one-way Watch protocol](../../conf-sync/intentional-design/no-ack-nack-control-plane-validation.md)
provides no challenge acknowledgment.

## Verification and re-evaluation

Controller ACME unit tests passed with simulated time, HTTP responses and an
in-memory Kubernetes transport. They cover delayed multi-domain readiness,
exact streaming comparison, unsafe targets, timeout, delay, cancellation,
expiry and cleanup without activation. Service regressions exercise the
persisted validation failure followed by a corrected generation. The simulated
CA covers a lost first notification response and failure after an earlier
notification was acknowledged.
The CRD coverage guard passed for the optional field and its duration pattern.
No live CA or cluster was used.
Revisit when changing token lifetime, egress policy, activation, serving
ownership or the handling of failed reservations.

## Resolution references

- `ctrl-svc-03` — fixed the unconditional propagation wait in the Controller.
