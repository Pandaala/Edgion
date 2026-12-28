---
name: review-link-sys
description: Review knowledge for link-sys, grouped by decision type.
---

# link-sys review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Intentional design

- [Controller-managed OAuth2 renewal and outage limits](intentional-design/credential-source-renewal-availability.md)
- [Redis TLS endpoint matching and the per-connector exception](intentional-design/redis-tls-endpoint-identity.md)
- [Provider-owned runtime and simple removal](intentional-design/provider-owned-runtime-and-simple-removal.md)

- [Best-effort log delivery during Gateway process exit](intentional-design/process-exit-log-delivery-best-effort.md)
- [Access-log fallback and external recovery](intentional-design/access-log-fallback-backfill-tradeoffs.md)
- [LinkSys core/runtime module split — `link_sys_core` (common) vs `link_sys` (gateway) — FIXED](intentional-design/core-runtime-module-split-naming.md)
- [LinkSys health metric: free-function emit + per-link label — NOT-AN-ISSUE](intentional-design/health-metric-free-function-and-cardinality.md)
- [`DataSender::healthy()` intentional non-flips & disk-probe tradeoffs — DESIGN-TRADEOFF](intentional-design/healthy-semantics-intentional-non-flips.md)
- [Kafka `healthy` flag uses `Ordering::Relaxed` — NOT-AN-ISSUE](intentional-design/kafka-health-flag-relaxed-ordering.md)
- [Kafka broker dialing remains SDK-owned without in-process egress classification](intentional-design/kafka-broker-dialing-sdk-owned.md)
- [LinkSys store.rs dispatch functions — Extract-Function / Dedup — DESIGN-TRADEOFF](intentional-design/link-sys-dispatch-extract-function.md)
- [LinkSys webhook `webhook_call` Ok-arm — Extract-Function — DESIGN-TRADEOFF](intentional-design/webhook-call-extract-function.md)

## Regression guards

- [Cross-namespace Redis and Webhook consumer grants](regression-guards/consumer-reference-grants.md)
- [Elasticsearch HTTP errors omit endpoint details](regression-guards/elasticsearch-http-error-redaction.md)

- [Elasticsearch health responses are bounded before parsing](regression-guards/elasticsearch-health-response-bound.md)

- [Elasticsearch date patterns are validated before runtime reuse](regression-guards/elasticsearch-date-pattern-admission.md)

- [CredentialSource memory publication retains one active token](regression-guards/credential-source-single-active-memory.md)
- [OAuth2 response lifetimes and explicit defaults](regression-guards/credential-source-token-lifetime.md)

- [HTTPDNS clients are prepared and owned by configuration generations](regression-guards/httpdns-prepared-runtime.md)

- [Etcd supported configuration and upstream SDK boundary](regression-guards/etcd-configuration-and-message-boundaries.md)

- [Removed Webhook fields produce unknown-field feedback](regression-guards/webhook-removed-fields-unknown-feedback.md)
- [LinkSys providers share TLS fingerprint encoding](regression-guards/shared-tls-fingerprint-encoding.md)
- [Published generation owns LinkSys health transitions](regression-guards/published-generation-health-transition-ownership.md)
- [LinkSys hot reload reuses equal material and does not promise queue drain](regression-guards/link-sys-hot-reload-reuse-and-retirement.md)
- [A LinkSys forced rebuild survives ordinary replay](regression-guards/forced-rebuild-survives-ordinary-replay.md)
- [Full-set omission cannot resurrect removed LinkSys resources](regression-guards/full-set-retain-serializes-join-replay.md)
- [A superseded LinkSys publication keeps the runner alive](regression-guards/persistent-runner-publish-supersession.md)
- [Kafka producer state has per-client aggregate bounds](regression-guards/kafka-aggregate-queue-bounds.md)
- [Kafka producer tasks terminate before generation shutdown completes](regression-guards/kafka-producer-generation-shutdown.md)
- [Redis configuration fields have one validated runtime meaning](regression-guards/redis-configuration-contract.md)
- [Redis DNS and egress policy is enforced at every redis-rs dial](regression-guards/redis-dial-time-egress-policy.md)
- [Redis pool health is aggregate and connection logs are transition-only](regression-guards/redis-pool-aggregate-health.md)
- [ResolvedTarget Has No Webhook Compatibility Alias — FIXED](regression-guards/resolved-target-has-no-webhook-compatibility-alias.md)
- [LinkSys outbound TLS enablement and shared loading](regression-guards/shared-outbound-tls-loading.md)
- [Managed outbound health is per destination and always time-bounded](regression-guards/managed-outbound-per-destination-health.md)
  (RedisTls handshake coverage; container reuse identity is owned by testing)
- [OTLP provider ownership and safe transport](regression-guards/otlp-provider-ownership-and-egress.md)
- [Webhook preparation precedes unified runtime publication](regression-guards/webhook-publication-outside-generic-lifecycle.md)
- [Redis Cluster recovery survives loss of the configured seed](regression-guards/redis-cluster-seed-loss-recovery.md)

