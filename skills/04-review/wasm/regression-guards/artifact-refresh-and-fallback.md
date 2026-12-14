---
name: artifact-refresh-and-fallback
description: Review WasmArtifact refresh metrics, readiness and request decisions.
knowledge_type: regression-guards
---

# Artifact refresh failures and pinned fallback decisions

## Conclusion and scope

Keep three observations separate. The Controller reports missing or denied
inputs through [resource conditions](../../handler-requeue/regression-guards/wasm-secret-refs-status-derivation.md).
FileSystem and etcd store status separately from the raw spec. Read the
published `spec.current_status` condition types and statuses through
`visit_cached`, checking that the raw artifact still exists. Kubernetes
continues to use reflector status. The bounded abnormal-resource snapshot
updates on its next tick and does not identify a specific Secret.
The Gateway observes OCI Always refresh attempts on the EdgionConfigData slot.
Only the consumer knows whether it ran a retained guest or a fallback.

## Rationale and evidence

Previously Slot::start skipped probe errors alongside unchanged digests.
Replacement errors preserved Ready, so a healthy old guest could mask a stalled
rollout. Count a failed probe or replacement once inside the active task gate.
Exclude initial preparation, obsolete work, repeated rejected digests and
private guest failures. Keep the cumulative count and current flag on the
slot behind authenticated status. Replacing the slot starts new diagnostics.
The Common dynamic facade retains admitted identities and expires idle epochs.
Use one fixed Gateway counter to avoid stale identities after withdrawal.

Deployment selection checks read scope and generation before capturing the
candidate index and retention decision. Use that entry's immutable candidate
list when logging, including deferred response activation. Do not infer the
decision from later status. Combine unavailability with the existing fail
decision and keep its metric reason. Follow the [logging boundary](../../observability/regression-guards/wasm-request-path-tracing-removed.md).

## Verification and re-evaluation

The five Common metric catalog tests and the 109-family inventory guard passed.
The Controller `observe::status_metrics wasm_artifact` filters passed 24 tests
including missing Secret, recovery, deletion and grant changes. The Gateway
`wasm` filter passed 299 tests including the OCI refresh, request and
attached-response regressions. The FS integration run passed 11 Wasm cases,
WasmRuntimeOwnership (one pinned fallback in the stream access log) and the
cache-residue check. No live Kubernetes or etcd cluster was exercised.
Revisit if the recorder gains immediate
resource retirement, status ownership changes or bindings cross deployments.

## Resolution references

- `wasm-artifact-refresh-observability` (2026-12-14), observability improvement.
