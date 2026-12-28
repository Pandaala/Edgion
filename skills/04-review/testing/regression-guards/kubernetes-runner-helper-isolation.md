---
name: kubernetes-runner-helper-isolation
description: Use when extracting a single Kubernetes runner function for a standalone shell test.
knowledge_type: regression-guards
---

# Isolate Kubernetes runner helpers in standalone tests

## Conclusion and scope

The startup fragment sourced by `run_k8s_dynamic_integration_test.sh` contains
only `restart_gateway_after_initial_fixtures` from `run_k8s_integration.sh`.
The [full runner](../../../05-testing/02-k8s-integration-testing.md) owns
cluster preflight. The standalone test supplies fake kubectl and Pod identities.

## Rationale and evidence

When `trigger_reload` disappeared, the old awk range copied through EOF.
Sourcing that fragment called `preflight_kubernetes_cluster` without its earlier
definition and exited 127 before the dynamic, final-gate and restart assertions.
The extractor now prints the helper's closing brace and exits immediately.

## Alternatives and limits

Using the next function name would recreate the dependency on runner ordering.
The separate dynamic and final-gate fragment intentionally includes multiple
functions. These shell tests do not establish live cluster readiness.

## Verification and re-evaluation

`bash edgion-tests/k8s/scripts/common/tests/run_k8s_dynamic_integration_test.sh`
reached its final OK both normally and with an exported preflight function that
exits 99 on invocation. The extracted text matched the complete helper.
Recheck extraction if a line containing only a single unindented closing brace
can occur inside the helper or stops marking its end.

## Resolution references

- `kubernetes-dynamic-runner-test-extraction` — fixed standalone startup isolation.
