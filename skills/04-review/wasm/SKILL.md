---
name: review-wasm
description: Review knowledge for wasm, grouped by decision type.
---

# wasm review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Regression guards

- [Artifact refresh failures and pinned fallback decisions](regression-guards/artifact-refresh-and-fallback.md)

- [Request execution, process-wide instance admission and attached response lifecycle](regression-guards/request-execution-lifecycle.md)

- [Terminal-safe inspection text](regression-guards/terminal-safe-inspection.md)
- [Export signature ownership in compatibility reports](regression-guards/export-signature-ownership.md)
- [Explicit Go SDK selection for fixture builds](regression-guards/sdk-build-toolchain-selection.md)

- [Buffer ranges own their snapshot before guest allocation](regression-guards/buffer-range-snapshot-before-guest-allocation.md)
- [Guest header limits for hook writes and callout requests (wasm-01, wasm-03)](regression-guards/header-write-cap-per-phase.md)

- [Shared-data byte gauges aggregate live stores and balance destruction](regression-guards/shared-data-gauge-live-stores.md)
- [Plugin owner destruction closes background work](regression-guards/tick-quiescence-on-zero-reference-eviction.md)
- [Claim Wasm preload before copying task inputs](regression-guards/preload-claim-before-owned-inputs.md)
- [Wasm Body Counter Assertions Use Per-Request Deltas — FIXED](regression-guards/wasm-body-counter-delta-rerun-safe.md)
- [Wasm runtime isolation follows configured plugin instances](regression-guards/wasm-module-cache-key-runtime-config.md)
- [Wasm OCI token endpoint 5xx must honor the retry policy — FIXED](regression-guards/wasm-oci-token-5xx-retry-classification.md)
- [Wasm Request Bodies Use One Complete Terminal Callback — FIXED](regression-guards/wasm-whole-request-body-callback-contract.md)
- [Wasm URL source identity and error redaction](regression-guards/wasm-url-source-identity-redaction.md)

## Intentional design

- [Guest metric compatibility and access-log aggregation](intentional-design/guest-metrics-and-access-logs.md)
- [Wasm execution on request workers](intentional-design/request-worker-execution.md)
- [Bounded OCI artifact memory cache](intentional-design/bounded-oci-artifact-memory-cache.md)
