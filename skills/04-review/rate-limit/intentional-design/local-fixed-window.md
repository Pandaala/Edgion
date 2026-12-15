---
name: local-fixed-window
description: Review RateLimitLocal admission, fixed-window bursts and retry timing hints.
knowledge_type: intentional-design
---

# Local fixed windows and retry hints

## Conclusion and scope

For gw-plugin-04 the user accepted fixed-window admission and full-interval
backoff for RateLimitLocal. Keep the cost of one Pingora observation per
counted attempt. The same threshold controls Reject and Continue, including
[Redis overflow](../regression-guards/local-allowance-redis-overflow.md).

## Rationale and evidence

In `edgion-gateway/src/plugins/http/rate_limit_local/plugin.rs`, `get_rate`
initializes a Rate per plugin instance. In Pingora 9eb88ed, `Rate::observe`
rotates on demand and increments only the current CMS slot. The first counted
request after expiry starts a fresh window across keys. Attempts above the
limit still count. A key can use two windows' allowances in a short burst.

## Alternatives and limits

Reading `rate_with` after `observe` costs another rotation check and usually
two CMS lookups. The calls can straddle a window change. Weighting previous
attempts would also change admission and Redis traffic. A separate clock
would drift from request-driven rotation.

For counted requests, `add_headers` and `reject_request` use the full interval.
The reset estimate adds integer interval seconds to integer Unix seconds and
can equal the current second. Quota rejection rounds Retry-After up, so clients
may wait longer than needed. Missing-key denial still omits Retry-After.

## Verification and re-evaluation

A standalone probe against 9eb88ed observed the first count in a fresh window
as 1 after 100 earlier attempts, with a weighted estimate of 101 per second.
Revisit if the dependency exposes a same-observation deadline or the product
requires smoother admission or precise timing. The concurrent reset defect
remains open in [pmisc-01](../../../../tasks/block/pmisc-01-rate-limit-local-pingora-rate-reset-assert.md).

## Resolution references

- gw-plugin-04 — accepted admission and timing tradeoffs. See the separate
  [positive interval guard](../regression-guards/local-interval-validation.md).
