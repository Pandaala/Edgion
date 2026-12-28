---
name: review-supply-chain
description: Review knowledge for supply-chain, grouped by decision type.
---

# supply-chain review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Mandatory design

- [Pingora Fork Branch and Lockfile Policy](mandatory-design/pingora-fork-branch-lock-policy.md)

## Regression guards

- [Advisory version floors for shared and Gateway dependencies](regression-guards/advisory-version-floors.md)
- [Allocator Features Select the Dependency and Binary Allocator Together](regression-guards/allocator-feature-surface.md)
- [Rustls TLS 1.3 Encryption-Level Validation](regression-guards/rustls-tls13-encryption-level-validation.md)

## Compatibility constraints

- [Tokio 1.54+ requires the Pingora zero-capacity read-buffer fix](compatibility-constraints/pingora-tokio-zero-capacity.md)

## Intentional design

- [Maintenance-Mode Crate Acceptance — DESIGN-TRADEOFF](intentional-design/maintenance-mode-crate-acceptance.md)
