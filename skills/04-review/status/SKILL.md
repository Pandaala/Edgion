---
name: review-status
description: Review knowledge for status, grouped by decision type.
---

# status review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Mandatory design

- [Foreign entries in Gateway API status lists are preserved, never reclaimed](mandatory-design/foreign-status-entry-preservation.md)

## Intentional design

- [Accepted stale Route status at the parent list limit](intentional-design/route-parent-status-overflow.md)

## Regression guards

- [Advisory Edgion annotation diagnostics](regression-guards/annotation-diagnostics.md)

- [GatewayClass reporting and publication](regression-guards/gatewayclass-reporting-and-publication.md)

- [Deployment-partitioned observations](regression-guards/deployment-partitioned-observations.md)

- [Deterministic condition messages](regression-guards/deterministic-condition-messages.md)
- [Shared configuration status is deployment-independent](regression-guards/shared-config-status-deployment-independence.md)

- [Kubernetes status writes use their raw snapshot version](regression-guards/kubernetes-status-snapshot-concurrency.md)
- [Canonical parent status ownership](regression-guards/canonical-parent-status-ownership.md)

- [EdgionBackend partial pools keep ResolvedRefs false](regression-guards/ai-backend-partial-pool-keeps-resolvedrefs-false.md)
- [Gateway backend client certificate drives Gateway ResolvedRefs](regression-guards/gateway-backend-client-certificate-resolved-refs.md)
- [Inbound PROXY trust reference status reasons](regression-guards/inbound-proxy-trust-reference-status-reasons.md)

- [Native status sidecar cleanup](regression-guards/native-status-sidecar-cleanup.md)
