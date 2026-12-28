---
name: review-packaging
description: Review knowledge for standalone packages, container images and runtime entrypoints, grouped by decision type.
---

# packaging review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Regression guards

- [Product compilation across Docker image modes](regression-guards/product-image-compilation.md)
- [Release Cargo Cache Reuse Across Architectures](regression-guards/release-cargo-cache.md)
- [Runtime Image Entrypoint Is Fixed at Build Time](regression-guards/runtime-image-entrypoint.md)
- [Standalone package asset staging](regression-guards/standalone-package-staging.md)

## Intentional design

- [Gateway Optional Subsystems Are Cargo Features With Fail-Closed Placeholders](intentional-design/gateway-optional-subsystem-features.md)
