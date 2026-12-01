---
name: service-round-robin-start-position
description: Use when reviewing the starting position of a newly built Service endpoint round-robin selector.
knowledge_type: regression-guards
---

# Service endpoint round-robin starting position

## Conclusion and scope

Each rebuilt Service section samples its round-robin start uniformly from the
normalized weighted slots. Empty and single-slot rotations start at zero.
Subsequent requests advance the existing atomic cursor. The default policy and
the empty-key consistent-hash fallback each build their own rotation.

## Rationale and evidence

For infra3-02, sorting ready endpoints by address and starting every new
selector at zero made replicas repeatedly favor the same prefix whenever the
interval between rebuilds was shorter than a rotation. In the discovery
coordinator, a matching Service content fingerprint reuses the old projection.
On rebuild, `materialize_section` passes ready backends to `CompiledSelectors::build`
and `RrCore::build` constructs a fresh `RoundRobinSelector`.

## Verification and limits

`rebuild_starts_at_the_sampled_weighted_slot_and_wraps` exercises each possible
start for weights 2:1 through the build path and checks a complete rotation.
`selector_sets_are_built_only_for_unique_final_resolved_sections` covers
selector reuse on an identical discovery update and rebuilding on changes.

The 19 round-robin unit tests passed. The `HTTPRoute/Backend/LBRoundRobin`
suite observed exactly four requests per endpoint for both three endpoints
in one slice and four across two slices. In a separate live EndpointSlice
update, the Gateway rotated across two, then three, then two ready sockets.
Over four cycles after each update, every ready socket served four requests.

Independent starts may coincide. Revisit this rule if selector generations
begin sharing cursors or the endpoint rotation representation changes.
