---
name: wasm-plugin-integrity-pin-isolation
description: Review Wasm integrity pins when plugin instances load, reuse, or refresh modules.
knowledge_type: regression-guards
---

# Verify integrity per WasmArtifact

## Conclusion and scope

Each EdgionConfigData WasmArtifact owns its integrity policy. HTTP(S) requires a SHA-256 pin. Verify every configured pin over the final module bytes before publishing, including OCI cache hits and tag refresh. A changed pin invalidates the old slot for new selections. Distinct plugin entries can safely reuse immutable compiled code from the same authorized slot.

## Historical correction

The former source-keyed runtime cache allowed a contradictory pin to reuse a successful entry. The later plugin-owned loader is also retired. Keep the verification at the artifact boundary.

## Evidence and verification

Review `edgion-gateway/src/plugins/http/wasm/vm_manager/artifacts.rs` and the WasmRuntimeOwnership digest mismatch and recovery scenario. See [plugin isolation](../../wasm/regression-guards/wasm-module-cache-key-runtime-config.md).
