---
name: review-controller
description: Review knowledge for controller, grouped by decision type.
---

# controller review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Intentional design

- [Configuration center deployment choices](intentional-design/config-center-deployment-choices.md)
- [Kubernetes HA modes and configuration publication](intentional-design/kubernetes-ha-modes.md)
- [Local cache readiness deadline and ConfigSync publication](intentional-design/local-cache-readiness-deadline.md)
- [Non-Kubernetes runtime events start after initialization](intentional-design/non-kubernetes-pre-init-runtime-events-unsupported.md)
- [DNS resolver refreshes on a fixed interval, not record TTLs](intentional-design/dns-resolver-fixed-interval-refresh.md)

## Regression guards

- [Controller DNS resolver: cache-driven work set and in-memory publication](regression-guards/dns-resolver-cache-driven-work-set.md)

- [FS initialization delivery and backpressure](regression-guards/fs-initial-delivery-backpressure.md)

- [Structured file initialization and resource parsing budgets](regression-guards/structured-file-init-envelope.md)

- [Configuration writer error has one export](regression-guards/conf-writer-error-single-export.md)
- [Reference-manager APIs use canonical names](regression-guards/reference-manager-canonical-surface.md)
- [TLSRoute canonical API ingress](regression-guards/tls-route-canonical-api-ingress.md)

- [BackendTLSPolicy canonical API ingress](regression-guards/backend-tls-policy-canonical-api-ingress.md)
- [Source-scoped watch snapshots and one-time bootstrap](regression-guards/source-scoped-watch-snapshots.md)
- [Initialization completion starts only one worker](regression-guards/single-worker-initialization.md)
- [Workqueue producers can enqueue while their own worker is busy](regression-guards/workqueue-producer-progress.md)
- [Etcd resource keys are authoritative over content identity — FIXED](regression-guards/etcd-key-content-identity.md)
- [Leader-Job Call Sites — FIXED (helpers), three hardening proposals REJECTED](regression-guards/leader-jobs-call-site-consolidation.md)
- [Resource task supervision, recovery budgets, startup deadlines and liveness](regression-guards/liveness-probe-and-lifecycle-supervision.md)

## Superseded

- [DNS-owned family slice convergence — SUPERSEDED (no apiserver-written DNS slices)](superseded/dns-owned-family-slice-convergence.md)
