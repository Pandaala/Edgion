---
name: local-rejection-header-precedence
description: Review overlapping quota fields on HTTP replies from chained local limiters.
knowledge_type: regression-guards
---

# Local rejection quota header precedence

## Conclusion and scope

For ordinary HTTP, a rejecting RateLimitLocal owns the quota fields it emits.
Earlier fields with other names survive. Respect `showLimitHeaders` and
`headerNames` on each entry, including partial custom sets.

## Rationale and evidence

Previously an allow queued a Set, while a rejection wrote directly to the
response. The later drain in PingoraSessionAdapter::write_response_header
replayed the allow over the rejection. With 100 per minute followed by
1 per ten seconds, request two could return 429 with 98 remaining.
In [RateLimitLocal](../../../../edgion-gateway/src/plugins/http/rate_limit_local/plugin.rs),
both HTTP paths now queue their values in execution order. PendingHeaderOp::Set
replaces matching names case-insensitively. The adapter retains framing control.

## Alternatives and limits

Keep the [full-interval retry policy](../intentional-design/local-fixed-window.md).
Missing-key denial omits Retry-After and retains a configured zero retryIn.
The gRPC trailers-only writer builds fresh headers and drains the queue,
so the rejecting plugin keeps its HTTP fields on the original response there.
The [shared quota name validator](response-header-name-validation.md)
rejects custom names colliding with Retry-After before execution.

## Verification and re-evaluation

The [HTTP regression test](../../../../edgion-gateway/tests/unit/plugins/http/rate_limit_local/plugin_test.rs)
uses Pingora H1 over an in-memory stream. Recheck default, case-insensitive
custom and distinct names, unrelated queued fields and allow responses when
changing the queue order or local response writer.

Before the fix, `rejecting_limiter_owns_matching_http_headers` observed 100
instead of 1 on the 429. After the fix, all 20 tests selected by
`cargo test -p edgion-gateway --lib -- rate_limit_local self_written_response_drains_queue_with_framing_protected grpc_reroute_still_drains_via_trailers_path`
passed.

## Resolution references

- gw-plugin-04 R2 (`rate-limit-local-rejection-header-precedence`) — fixed.
