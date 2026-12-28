---
name: review-acme
description: Review knowledge for acme, grouped by decision type.
---

# acme review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Intentional design

- [ACME service.rs Shape — Audited Tradeoff](intentional-design/acme-service-shape.md)
- [Certificate renewal scheduling scope](intentional-design/renewal-scheduling-scope.md)

## Regression guards

- [Certificate Secret ownership](regression-guards/certificate-secret-ownership.md)
- [ACME credential reference target identity](regression-guards/secret-reference-target-identity.md)
- [ACME account restoration uses one Secret key](regression-guards/account-secret-canonical-key.md)
- [ACME HTTP-01 GatewayRef serving ownership](regression-guards/acme-http01-gatewayref-serving-ownership.md)
- [HTTP-01 challenge readiness](regression-guards/http01-challenge-readiness.md)
- [ACME scheduler fencing, renewal retries and recovery](regression-guards/acme-scheduler-fencing-recovery.md)
- [fr-rhttp-01 — ACME HTTP-01 challenge host port-stripping preserves IPv6-literal brackets](regression-guards/challenge-host-split-ipv6-literal.md)
- [Resource change notification backpressure](regression-guards/resource-change-notification-backpressure.md)
- [Resource change notification gating](regression-guards/resource-change-notification-gating.md)

## Superseded

- [DNS-01 retirement and historical findings](superseded/dns01-retired.md)
