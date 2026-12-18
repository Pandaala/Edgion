---
name: all-endpoint-status-admission
description: Review process-wide admission and raw body limits for on-demand endpoint queries.
knowledge_type: intentional-design
---

# AllEndpointStatus query admission

## Conclusion and scope

Keep three process-wide permits for complete diagnostic queries. Each query
owns an aggregate response through downstream writes. This limits how many
such queries can hold results at once, even after their probes finish.
Periodic [active health checks](probe-semaphore-per-cycle.md) have a different
unit of work under [design rule U](../../../00-design-rules.md#u-gateway-hot-path-performance--bounded-memory).

## Rationale and evidence

In [the plugin](../../../../edgion-gateway/src/plugins/http/all_endpoint_status/plugin.rs),
`run_request` checks the rate interval (429) before waiting up to five seconds
for a query permit (503 on timeout). A slow downstream can occupy a slot
while no probes are running. Three such queries can delay another route.
`fan_out_requests` separately limits concurrent probes per query to the smaller
of `concurrencyLimit` and the selected endpoint count.

The [hard limits](../../../../edgion-resources/src/resources/edgion_plugins/plugin_configs/all_endpoint_status.rs)
allow up to 150 simultaneous probes across three queries. The product
3 × 50 × 16 KiB bounds raw body bytes retained from endpoints. Optional
headers, lossy UTF-8 conversion and serialized JSON can increase heap usage.

## Alternatives and limits

The user accepted cross-route waiting and possible 503s for this diagnostic
operation. A global per-probe semaphore alone would leave completed aggregates
outside its scope. Separate outbound and retained-byte budgets add accounting
and failure paths without a demonstrated throughput requirement.

## Verification and re-evaluation

Source inspection traced the permit through `send_json_response_with_headers`
and checked `read_body_limited` and JSON serialization. No load test or heap
measurement established a bottleneck or a total memory ceiling. Revisit if
operators observe sustained contention, need route isolation, or change
response ownership or size limits.

## Resolution references

- `all-endpoint-status-concurrency` (2026-12-18) — accepted query admission policy and corrected the memory comment.
