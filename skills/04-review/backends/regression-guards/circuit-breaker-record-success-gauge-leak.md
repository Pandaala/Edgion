---
name: circuit-breaker-record-success-gauge-leak
description: Current identity-bound Service outlier ownership and preserved regression boundary.
status: fixed
finding_id: g7-006 Issue A
closed: 2026-05-29
knowledge_type: regression-guards
---

# Service ejection lasts through cooldown and settles its gauge once

Service completion tokens identify the policy that applied at selection. A
request selected before ejection can report success during the same policy
generation. Previously, that completion cleared both the passive deadline and
the runtime selection gate, sending new traffic back early (gw-infra-04).

Under the coordinator's endpoint completion lock, `record_service_success`
resets consecutive failure counters and retains backoff history. An active
deadline keeps the selection gate, the ejection-cap reservation and the gauge
contribution in place. Selection, completion or percent-cap arbitration that
observes expiry releases the ejection once. Policy changes also clear active ejections. Retirement
settles the gauge while freezing eligibility for retained selections. The
coordinator rejects completions from a superseded policy or membership.

The shared `PassiveEjectionState::record_success` clears a failure-ejection
window immediately and preserves any explicit provider cooldown for AI
credentials. Plugin completions and active health checks follow the
[managed outbound health rule](../../link-sys/regression-guards/managed-outbound-per-destination-health.md).
Using `record_success` for a Service endpoint completion would reopen
the endpoint early (gw-infra-04 follow-up, `passive-ejection-success-rustdoc`).

An upstream HTTP 429 follows this Service success path before route retry handling,
including when the route lists 429 in `retry.codes`. It breaks a run of failures before
the threshold and preserves an active ejection after the threshold. The
[overload penalty proposal](../../../12-algorithms/lb-overload-penalty.md) describes
neutral 429 accounting as a possible change (gw-infra-04 follow-up,
`lb-overload-proposal-service-429-ejection`).

The historical g7-006 Issue A fix recovered a gauge when removing an ejected
hash entry. That execution wrapper and drain path are removed under ARCH-018;
entry removal is no longer the normal success contract. Preserve the balance
invariant, not the obsolete `ejected_at`/entry-removal recipe.

`in_flight_success_preserves_ejection_and_gauge_until_expiry` captures a real
completion token before ejection. It checks the passive state, selection gate
and gauge after a late success, then advances the test deadlines and verifies
once-only settlement and retained backoff. Separate tests cover selection-led
expiry, policy replacement and retirement. The metric assertions use a local
recorder and a deterministic completion order.

`service-outlier-expired-ejection-cap` exposed a gap when active health
rejection bypassed passive selection and an idle endpoint received no
completions. Counting stored passive deadlines kept an expired slot occupied.
Arbitration looks up endpoints with registered failures in the captured
membership and reconciles the ones marked ejected before granting a slot.
Each peer must still carry the candidate's policy under its
completion lock. A frozen entry counts according to its state at retirement.
The two-endpoint regression
`percent_cap_releases_expired_ejection_while_active_health_still_rejects_endpoint`
checks denial before expiry, transfer of the slot with no intervening read on
the first endpoint, and once-only gauge settlement.
`pending_candidate_cannot_settle_ejection_from_replacement_policy` holds an
old candidate across policy replacement and verifies the new endpoint's
deadline survives the old scan.

When the cap denies a candidate, its failure counters and the class that first
reached threshold survive together. A later failure can obtain a slot without
changing the cause reported by `edgion_circuit_breaker_ejections_total`.
`cap_denial_preserves_the_failure_class_that_reached_threshold` covers a
gateway failure streak followed by a local-origin failure, then a fresh
local-origin streak after cooldown.

Re-evaluate whenever runtime settlement or completion fencing changes.
Source: outlier_detection/store.rs and discovery/coordinator.rs.
Provenance: g7-006 Issue A (2026-05-29); ARCH-018.
