---
name: btp-section-key-requeue-gap
description: Route changes that require backend policy ancestor reconciliation, including section-scoped and typed targets.
status: fixed
finding_id: btp-section-key-requeue-gap
closed: 2026-07-18
knowledge_type: regression-guards
---

# Route changes that wake backend policies

BackendTLSPolicy and EdgionBackendTrafficPolicy derive each Gateway ancestor
from a forwarding target, its referencing Routes, and those Routes' indexed
parent Gateway keys. Reprocessing a Route with the same parents and targets
should schedule zero backend policies. A listener section, rule weight or
mirror-only Service change leaves these inputs unchanged.

## Notification boundary

- When parent Gateway keys stay the same, notify policies for added or removed
  forwarding targets. When parent keys change, notify policies for both the
  previous and current targets, even when one side has no parents. A policy
  worker may have observed a newly registered parent with a previous target.
  Two empty parent sets contribute no Gateway ancestors.
- Look up policy owners by canonical target identity. Service and EdgionBackend
  have separate indexes. A Service port or policy target section can affect
  conflict evaluation, but all policies for that Service need its Route ancestry,
  including invalid or section-scoped policies. Deduplicate a policy that targets
  more than one affected backend.
- Capture the old parents before early Gateway registration. Preserve unchanged
  forwarding edges throughout parsing so a concurrent policy worker can read
  them. Notify after replacing the indexes so the receiving worker sees current
  relationships even when delete and recreate coalesce into one apply.
- Register HTTP mirror dependencies before authorization and availability reads.
  Mirror-role Service keys only wake mirror consumers on Service events.

The historical `btp-section-key-requeue-gap` fix stripped section suffixes while
scanning conflict keys. Current policy discovery uses raw target registrations,
so it also covers policies ineligible for conflict arbitration. The follow-up
`route-backend-policy-requeue-inputs` from `ctrl-proc-01` removed redundant
Route notifications and kept the separate Route-to-Gateway attachment gate.
HTTPRoute still emits its listener-resolution INFO event during reconciliation.
Queue counts distinguish policy scheduling from that diagnostic.

## Verification and re-evaluation

On the `d10a3b5b6` baseline, a weight-only GRPCRoute update scheduled each
policy kind once. The same queue assertion now records zero for both kinds.
The Route worker tests also check selective retargeting, reparenting, deletion
and coalesced recreation. The `AiBackendPolicyIntegration`
dynamic scenario deletes and recreates the only forwarding Route and checks both
policies' published ancestor lists. Revisit the comparison if
`resolve_policy_ancestor_gateways_for_targets` starts consuming additional
Route fields or the target identity or index registration timing changes.
