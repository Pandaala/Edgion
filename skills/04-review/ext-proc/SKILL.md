---
name: review-ext-proc
description: Review knowledge for ext-proc, grouped by decision type.
---

# ext-proc review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Regression guards

- [Processor mutation permissions and invalid actions](regression-guards/header-mutation-permissions.md)

- [Concurrent streams on a shared processor channel](regression-guards/shared-channel-stream-concurrency.md)

- [Opaque header projection, typed mutations, and local replies](regression-guards/opaque-header-fidelity.md)

- [Unsupported outbound TLS identity policies fail closed](regression-guards/unsupported-outbound-tls-identity-fails-closed.md)
- [ExtProc request-body replacement, owner terminalization, and interactive Continue-and-Replace](regression-guards/ext-proc-interactive-continue-and-replace.md)
- [BODY-003 — ExtProc Phase Verdict Matching — FIXED](regression-guards/ext-proc-phase-verdict-matching.md)
- [Trailer mutation never panics on HeaderMap capacity](regression-guards/trailer-mutation-header-map-capacity.md)
- [Header mutations are capped at 256 set entries (panic-audit wasm-01)](regression-guards/header-mutation-operation-cap.md)
