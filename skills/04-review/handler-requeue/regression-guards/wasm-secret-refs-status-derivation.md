---
name: wasm-secret-refs-status-derivation
description: Use when reviewing Wasm fetch/OCI owning reference resolution, activity, authorization and usable-material status.
status: fixed
finding_id: contract-02
closed: 2026-07-18
knowledge_type: regression-guards
---

# Wasm fetch and OCI reference status

## Current boundary

EdgionConfigData owns WasmArtifact Secret and ConfigMap dependencies. Derive status from the same selected source, namespace defaults, grant checks and usable material as binding. Compare missing, denied, malformed and restored credentials for signed URLs, headers, TLS and registry auth. An unbound explicit credential must block acquisition even when bytes are cached.

Check that status reads never mutate the dependency graph or expose resolved values. Secret and ReferenceGrant updates must requeue the artifact owner. EdgionPlugins binds the read proof for each artifactRefs candidate, independently of source credentials.

## Historical references

- `tasks/review-wasm-issues/contract-02-invalid-wasm-secrets-report-resolved.md`
  (closed 2026-07-18).
- [Wasm cache runtime identity](../../wasm/regression-guards/wasm-module-cache-key-runtime-config.md).
- [Historical OCI purge clamp](../../cpu-memory/superseded/wasm-oci-purge-interval-zero-clamp.md).
