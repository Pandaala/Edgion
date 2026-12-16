---
name: upstream-selection-priority
description: Review ordinary HTTP jump competition, regional routing and delayed selection effects.
knowledge_type: regression-guards
---

# Upstream priority and final selection effects

## Conclusion and scope

Follow the [selection specification](../../../01-architecture/02-gateway/upstream-selection-arbitration.md).
Ordinary choices share request state across scopes. Never sort the plugin list.
Route authors can outbid a global choice. A higher priority permits evaluation,
including Reject. Fallback cannot displace the earlier target.

## Rationale and evidence

The original gw-plugin-06 report identified repeated policy code and late
conflicts. Conflicts already had plugin logs. The consequential gap was that a
later DirectEndpoint could return 400 before reaching the occupied jump slot.
`skip_upstream_selection` checks eligibility before ordinary key resolution.
RegionRoute checks only in `route_to` after local pass-through. Applying the
same early gate to regional evaluation would suppress hash writes and the
configured failure policy. A matched GRPCRoute still evaluates region rules
and local success but skips remote publication. An External jump would hide
its Service from `selected_service_target` during policy admission even if
the adapter skipped dye. A gRPC request on an HTTPRoute retains HTTP routing. `EdgionHttpContext::try_set_jump` enforces the
comparison again. GraphQL strict conflicts still fail and
[backendRef restrictions](backendref-upstream-jump-plugin-scope.md) still apply.

## Alternatives and limits

Keep the independent plugins and Canary profile semantics. Reordering would
move conditions across mutations. Deleting old dye by name could erase later
plugin writes. `record_upstream_success` renders immediately under the current
plan but only `commit_upstream_selection` publishes the winner. Intermediate
plugins cannot read provisional success. Local RegionRoute success remains
independent. Use existing access-log plugin entries for skips and overrides.

## Verification and re-evaluation

The gw-plugin-06 run passed the resource transport test and the five local
plugin suites (64 cases), including the access-log skip/override probe and
the earlier 403 reply. CanaryHotSwap passed the priority change and restoration.

Recheck the transport defaults test, jump tests, adapter record-outcome tests,
Canary, CanaryHotSwap and RegionRoute when adding a publisher, moving cache
binding, changing header mutation paths or changing the strict GraphQL contract.
Include explicit zero, ties, late credential edits and earlier local responses.

## Resolution references

- gw-plugin-06 (P3, upstream arbitration and success dye). Plugin consolidation
  and a weighted Canary are outside the selected change.
