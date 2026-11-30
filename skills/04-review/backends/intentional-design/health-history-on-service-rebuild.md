---
name: health-history-on-service-rebuild
description: Use when reviewing active probe failures or passive ejection history across a Service discovery rebuild.
knowledge_type: intentional-design
---

# Health history starts fresh after a Service discovery rebuild

For gw-infra-02, the project chose to reassess all ready backends when discovery
rebuilds the Service projection. A recovered backend can receive traffic again
without waiting out a previous ejection. An address reused by another Pod does
not inherit its predecessor's failures. This applies even to surviving endpoints
whose own address and port are unchanged. A semantic no-op reuses the projection.
See the [runtime health identity contract](../../../01-architecture/02-gateway/07-backends.md#runtime-health-identity).

`materialize_section` assigns fresh endpoint incarnations. In `activate_service`,
`EndpointRuntimeState::fresh` starts eligible with zero consecutive probe counters
and no ejection. Retirement removes the old passive ejection record, including its
cooldown and backoff history. Completions carrying the old endpoint identity cannot
change the new state. Readiness remains a separate selection gate.

The accepted cost is that a still-failing ready endpoint can receive traffic again.
Repeated rebuilds can interrupt the accumulation of failures before a threshold
is reached. Carrying state by socket or slot proof would require defining endpoint
continuity: the proof includes the Service, port, readiness and slice origins but
does not identify a Pod by UID. Revisit if rollouts repeatedly readmit failing
backends beyond the operator's error budget or the product requires continuous
isolation across membership changes.

The coordinator tests cover semantic no-ops, replacement identities and stale
health/outlier completions. The [publication and draining follow-up](../../../../tasks/todo/service-discovery-activation-and-draining.md)
tracks separate effects on healthy requests and the draining inventory.
