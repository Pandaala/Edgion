---
name: outbound-test-client-provider-isolation
description: Use when reviewing reqwest client construction in Gateway unit tests without binary startup.
knowledge_type: regression-guards
---

# Outbound test clients are independent of global rustls setup

## Conclusion and scope

Elasticsearch bulk tests use `bulk_test_client` in
`edgion-gateway/tests/unit/link_sys/providers/elasticsearch/bulk_test.rs`.
It calls `build_outbound_client` with proxies disabled. The retry tests use
scripted responses and paused time. They build requests without sending
them and no longer need loopback timeouts.

## Rationale and evidence

With workspace reqwest's `rustls-no-provider`, even plain HTTP fixtures can
panic at client construction before exercising any bulk logic. A previous
test installing Ring can hide this. The shared factory's default path uses
`apply_default_http_tls` and an explicit per-client Ring provider, as described
in [shared outbound TLS loading](../../link-sys/regression-guards/shared-outbound-tls-loading.md).

## Alternatives and limits

Installing a global provider in bulk tests could mask missing setup elsewhere.
Production TLS remains unchanged. Neither the former wiremock servers nor
the assumption that loopback port 1 is unreachable is needed in bulk tests.
The [broader Elasticsearch task](../../../../tasks/improve-issues/link-sys-elasticsearch-test-crypto-provider.md)
still tracks cases outside bulk.

## Verification and re-evaluation

Historically, six of 27 bulk tests panicked in reqwest 0.13.5. After the factory fix,
each of the three `invalid_date_format_*` and three `test_send_bulk_request_*`
tests passed in a fresh Gateway library test process with its exact filter.
All 27 passed together both serially and in parallel, and all 28 passed with
the Etcd apply pairing test included. Recheck isolated filters when reqwest
features, default TLS construction or test setup changes.

## Resolution references

- `isolate-elasticsearch-bulk-test-crypto-provider` (fixed, test setup only).
