---
name: elasticsearch-http-error-redaction
description: Review Elasticsearch bulk diagnostics and operation errors that can carry endpoint URLs.
knowledge_type: regression-guards
---

# Elasticsearch HTTP errors omit endpoint details

## Conclusion and scope

Elasticsearch bulk delivery and operations classify reqwest failures with
`http_error_kind` before logging or constructing an error. Preserve the operation
and a fixed category without retaining the URL or the original error chain.
Index creation, indexing and search keep the failure status instead of echoing
backend error documents. The existing-index exception still succeeds.

## Rationale and evidence

Reqwest errors can include signed paths and query parameters. Previously
`bulk.rs` logged the error directly and `ops.rs::cluster_health_at` formatted
it into an error consumed by both `EsLinkClient::init` and `health_status`.
Wrapping that error as an anyhow source would still expose it through Debug.
See [log safety](../../../03-coding/01-log-safety.md).

## Alternatives and limits

This protects HTTP failure diagnostics. It does not change endpoint admission,
successful response data, explicit endpoint inspection or the retry policy.

## Verification and re-evaluation

The two `endpoint_secrets_are_absent_from_*` tests use an unsupported scheme
so reqwest produces a URL-bearing failure without opening a socket. They check
bulk events, operation errors and health output. Both passed individually
and in the Gateway bulk and client test run. Recheck these sinks when
changing clients, error formatting or source propagation.
