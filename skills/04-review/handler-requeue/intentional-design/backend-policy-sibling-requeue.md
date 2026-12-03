---
name: backend-policy-sibling-requeue
description: Use when evaluating how the Controller finds and deduplicates competing backend policies for requeue.
knowledge_type: intentional-design
---

# Requeueing competing backend policies

BackendTLSPolicy and EdgionBackendTrafficPolicy each maintain their own conflict
index. During parse, each handler collects the policy's old siblings before
replacing its target registrations. If the effective target keys or creation
timestamp change, it requeues each distinct old or new sibling once. On deletion
it requeues the old siblings. For TLS policies the conflict key includes the
optional section name. See the [TLS handler](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/backend_tls_policy.rs)
and [traffic policy handler](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_backend_traffic_policy.rs).

The [reference index](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/ref_manager.rs)
uses hash lookups from the policy to its targets and from each target to its
registered policies. [Sibling collection](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/backend_tls_policy_ref.rs)
skips the policy itself and checks each candidate against a growing vector.
With S distinct siblings on one target, one collection performs S(S-1)/2
vector membership comparisons. An unchanged reconcile still collects the old
siblings. A change that triggers requeue also checks new siblings against the
old vector.

For `controller-backend-policy-sibling-dedup`, the maintainer accepted this
cost given that backend targets are usually set at initial configuration and
rarely changed in the expected workload. Small sibling lists require few
comparisons. A hash set could reduce comparisons for crowded targets but adds
hashing for small lists. The comparison count comes from source inspection;
deployment latency and sibling counts were not measured. Revisit if many
policies regularly compete for the same targets or profiling shows sibling
collection consuming material Controller reconciliation time.
