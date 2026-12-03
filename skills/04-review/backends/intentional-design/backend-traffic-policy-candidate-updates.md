---
name: backend-traffic-policy-candidate-updates
description: Use when evaluating the cost of updating competing backend traffic policy candidates in one Gateway configuration batch.
knowledge_type: intentional-design
---

# Backend traffic policy candidate updates during configuration publication

An incremental Gateway update can change several policies targeting one Service.
The Gateway retains eligible candidates in precedence order and publishes one
effective policy for that target. Keeping the candidates allows the next policy
to take over when the winner is removed. [Conflict arbitration and promotion](../../../01-architecture/05-resources/20-edgion-backend-traffic-policy.md#prepared-conflict-diagnostics-arch-336)

`partial_update_policies` resolves overlapping events for each policy key, then
calls `patch_reverse_index` for each resulting change. Adding M distinct eligible
policies to one empty target list in a batch performs M(M-1)/2 membership
comparisons and invokes sorting M times before publication. This work occurs
during configuration updates. [Gateway policy store](../../../../edgion-gateway/src/backends/policy/backend_traffic/store.rs)

For `backend-traffic-policy-batch-target-index`, the maintainer accepted this
cost and chose to keep the per-policy update. Grouping changes by target could
reduce repeated scans and sorts, but the review identified no measured
publication delay attributable to them. Revisit if representative batches
regularly change many policies for the same target or profiling identifies
candidate maintenance as a material part of publication time.
