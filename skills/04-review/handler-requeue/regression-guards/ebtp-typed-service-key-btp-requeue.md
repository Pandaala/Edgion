---
name: ebtp-typed-service-key-btp-requeue
description: Review the published TLS hostname inputs and Service subscriptions used for backend traffic policy revalidation.
status: fixed
finding_id: ctrl-03
knowledge_type: regression-guards
---

# TLS hostname changes revalidate affected Service traffic policies

An EdgionBackendTrafficPolicy with `upstreamAuthority` checks every declared
core Service target against the published BackendTLSPolicy validation hostnames
for that Service. An out-of-pattern hostname withdraws the transport eligibility
marker. With targets resolved it produces `Accepted=False/Invalid`. A missing
target for the ancestor takes precedence in status and reports `ResolvedRefs=False`.
The traffic policy retains its
declared Service subscription while rejected. The Gateway can use it again
after its own worker publishes a valid marker and it wins ordinary arbitration.

## Notification and validation

Compare the previous and current published TLS policy, including withdrawal.
For each canonical Service on either side, compare the optional hostname. A
change of section, CA material, status or generation alone cannot affect this
check. Read subscribers from the plain Service dependency key (`namespace/name`).
Schedule only traffic policies with a pattern that rejects an old or new hostname
on that Service. A change between two offending hostnames updates the diagnostic.
Deduplicate a policy subscribed to multiple affected Services.

The validator reads declared targets and hostnames from the published cache.
Reading a newer raw object can expose an intermediate hostname later coalesced
away, leaving no corresponding publication delta to repair the result. Read
only the required fields without copying resolved certificates. Keep the
TLS sibling index section-aware and the traffic sibling index typed.
Both indexes contain only arbitration participants.

Historically `ctrl-03` (2026-08-09) corrected a key mismatch between the TLS
notification reader and traffic policy conflict writer. `route-policy-01`
showed the limit of that correction: a rejected policy has no conflict entry
under any key. Declared dependencies supply the recovery edge directly, even
when Route parents and forwarding targets stay stable.

## Verification and re-evaluation

The Controller's `traffic_policy_recovery` worker tests cover withdrawal,
hostname correction, a remaining conflict, and a coalesced retarget. They check
the published ancestor condition and Service marker as well as queue fanout.
The EdgionBackendTrafficPolicy integration case `recovery_after_tls_policy_delete`
observes the rejected and recovered generations through the Gateway. The
[Route requeue guard](btp-section-key-requeue-gap.md) covers stable ancestry.
For `route-policy-01`, all 58 targeted Controller tests and all six policy
control-plane integration cases passed on a local mTLS Controller/Gateway pair.
Revisit the comparison if validation starts consuming a target section,
certificate material, a non-Service target, or a different policy snapshot.
