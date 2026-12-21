---
name: region-route-forwarding-limit
description: Review RegionRoute forwarding across independently updated gateways, hop limits, retries and local delivery.
knowledge_type: regression-guards
---

# Bound RegionRoute forwarding across gateways

## Conclusion and scope

An HTTP request can cross regions once by default. Each RegionRoute consumer
can raise `config.maxHops` up to 255 or set it to zero to keep counting without
enforcing a limit there. Enforce the receiving consumer's limit only if its
remote selection wins [upstream arbitration](../../../01-architecture/02-gateway/upstream-selection-arbitration.md).
Local handling remains possible even at the limit.

## Rationale and evidence

Two [valid tables](region-route-effective-table-validation.md) can disagree
on the owner of a hash during a rollout. Passing the hash between gateways
preserves the input, so each gateway can send the request back to the other.
One-step failover within a table and dial-time address checks cannot bound
the number of such HTTP forwards.

- The typed config omits both implicit and explicit `maxHops: 1` in transit.
  Strict older receivers reject an unknown field. They accept the omitted
  default without enforcing it. Preserve every nondefault value, including zero.
- In `routes/http/proxy_http`, early initialization consumes the reserved
  `X-Edgion-Region-Hop` into `EdgionHttpContext.region_hops` before plugins.
  Absence means zero. Duplicate or noncanonical values exhaust any enabled limit.
  CredentialInjector, RequestId, HeaderCertAuth, RemoteIp, auth identity
  headers, claim and payload projections, JweDecrypt forwarding, RegionRoute
  hash write-back and request dye reject that request destination through
  the shared `gwapi_types::REGION_HOP_HEADER` name.
- `RegionRoute::route_to` attaches the limit to the external jump. Replacing
  that choice replaces its limit. `pg_request_filter` checks `region_hop::next_hop`
  before committing success dye, binding the cache or dialing. Exhaustion records
  `RegionRouteHopLimitExceeded` and returns HTTP 508 through the shared error path,
  independent of configuration-error fallback. gRPC on HTTPRoute uses HTTP 200
  and gRPC INTERNAL. Matched GRPCRoute and typed AI dispatch ignore HTTP jumps.
- `pg_upstream_request_filter` calls `region_hop::publish` after header edits.
  Each retry carries the same incremented value, saturating at 255. Ordinary
  backends receive no count, so new service requests start independently.
  When a previous gateway receives 508, `pg_upstream_response_filter` checks
  the effective HTTPRoute retry codes exactly. Explicitly listing 508 can
  repeat a blocked forward.

## Alternatives and limits

The count confers no authority to select a region or bypass routing. Public
hash or direct-region inputs can still influence placement. Use trusted sources
for placement policy. The bound requires intermediaries to preserve the marker
and at least one enforcing gateway on a cycle. A fresh service request does
not continue the previous request's count. This guard cannot bound application
recursion or unrelated proxy forwarding.

## Verification and re-evaluation

The resource transport test `region_route_max_hops_survives_transport_and_rejects_invalid_types`
passed for omitted, zero, positive, maximum and invalid values.
A local round trip through the `RegionRouteConfig` definition from
`3601af940` accepted both omitted and explicit 1 after current serialization.
That reader rejected 0, 2 and 255 as unknown-field errors.
`region_route_inconsistent_tables_stop_before_the_return_jump` passed with
slot 600 owned by B on A and by A on B. Two attempts carried count 1 and the
return jump stopped before success dye or backend selection. The `region_hop`
unit tests passed for malformed input, saturation, priorities and retries.

The local RegionRoute suite passed 19/19 and `RegionRouteValidation` passed
on the shared filesystem topology. The scenario tested a simulated incoming
count, local delivery without the header, 508 with zero upstream attempts,
and changing one consumer from default to 2 to 0 and back. Loopback safety
still blocks permitted remote dials in this fixture. This run did not exercise
live cross-cluster forwarding. In a separate local RetryOnStatus check with
`codes: [502, 503]`, a 508 followed by 200 stopped at 508 on attempt one.
A 503 followed by 200 reached the second attempt.

Recheck when
changing early header processing, selection priority, retry preparation,
regional config publication or dispatch to a different protocol.

## Resolution references

- `gw-plugin2-03` (P2, fixed 2026-12-21). RegionRoute could repeatedly forward
  one request under inconsistent regional ownership.
