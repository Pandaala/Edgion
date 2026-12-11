---
name: token-bucket-deny-branch-persists-balance
description: Use when reviewing Redis token-bucket findings about complete state persistence, fractional refill carry, or weighted partial-refill coverage.
status: fixed
finding_id: B0061 / D0029
closed: 2026-09-06
knowledge_type: regression-guards
---

# Redis Token-Bucket Deny Branch Persists the Recomputed Balance — FIXED

## Conclusion

The shared `request_quota.lua` must persist the complete refill state for an existing
token bucket when it advances the timestamp: balance, timestamp, and fractional
remainder. Writing only the timestamp discards every
sub-cost refill. Resetting `ts` after an integer refill without carrying the fractional
numerator discards elapsed-time credit on both branches and can materially reduce throughput.

The quota commits the debit only when all policies pass. On denial, it can record
the full earned refill without spending any tokens. A fresh bucket starts full.

## Core Rationale

**1. Advancing `ts` without storing `tokens` destroys the refill.**

`edgion-gateway/src/plugins/common/redis_rate_limiter/request_quota.lua` recomputes the balance before
the allow/deny decision. If the deny branch persists `ts` alone, the next call reloads the
*old* balance but measures elapsed time from the *new* timestamp, so each denied attempt
silently throws away the whole tokens it just earned. With `cost = 3` on a bucket refilling
one token per second, the balance can oscillate between 0 and 1 forever.

The fractional remainder is a separate invariant. For a 3-token/1000-ms bucket sampled every
500 ms, each step earns 1.5 tokens. Flooring to one token and resetting `ts` loses half a token
per step, so only four tokens refill over two seconds instead of six. The script therefore
carries `elapsed * refill_rate % interval_ms` into the next call. It clears that remainder when
the pre-consumption balance reaches capacity, because a full bucket cannot bank additional
credit. A backward timestamp consumes or denies against the stored balance without moving
`ts` backward or changing the remainder.

The old per-policy hash used a missing remainder as zero. The quota-scoped
format stores the complete record together, and earlier hashes age out.

**2. The failure mode is invisible in operation.**

A permanently denied weighted caller looks identical to a correctly enforced limit: the
plugin emits ordinary rate-limit denials and the metrics show the limiter working. Nothing
distinguishes "budget genuinely exhausted" from "budget can never be reached", which is why
this needs a regression test rather than operational alerting.

**3. Regression layers are deliberately distinct.**

- The colocated tests anchor the commit boundary and carry/retry formulas in the
  Lua source and exercise an integer refill model. They run
  without a network.
- `edgion-tests/tests/token_bucket_partial_refill_redis.rs` is the execution test: against the
  real Redis fixture it drains the bucket, denies at one and at two accumulated tokens for
  `cost = 3`, then requires an allow at three. It uses the test-only explicit
  clock with a unique quota key, so it is deterministic and sleep-free. It is `#[ignore]`
  and runs only with the integration Redis fixture.
- `edgion-tests/tests/token_bucket_fractional_refill_redis.rs` exercises the fractional state
  against the same real Redis fixture. It proves a 3-token/1000-ms bucket sampled every 500 ms
  replenishes six tokens over two seconds across deny and allow branches, and covers
  saturation credit clearing, clock rollback, and retry rounding. Each
  scenario uses a unique quota key and explicit timestamps.

The two execution tests cover distinct boundaries: the partial-refill test proves whole-token
balance persistence for weighted requests, while the fractional-refill test detects lost elapsed
credit and validates the complete three-field state lifecycle.

The source test alone is insufficient: a rewrite that restructures the Lua can satisfy or
carry along a string assertion while changing real behavior. The execution test alone is
insufficient: it does not run in ordinary `cargo test`.

## Fix Suggestions Not Accepted

- Advance the timestamp alone on denial, which drops earned refill.
- Reset `ts` after flooring a refill without persisting the fractional numerator — reduces the
  configured refill rate under common request cadences.
- Retain refill remainder while saturated — banks credit beyond bucket capacity.
- Replace the source-contract test with the real-Redis test — the latter is ignored by default.
- Replace the deterministic clock tests with wall-clock sleeps.

The shared Redis rate-limiter numeric domain validates the Lua/Rust arithmetic
bounds across HTTP and Stream callers. This guard relies on that bounded domain
while independently preserving the deny-branch balance behavior.

## Re-evaluation Triggers

Re-evaluate changes to the refill arithmetic, the stored record, the denial
write set, or the relationship between the runtime and test clocks.

## Reference Cases

- B0061 (Gateway quality campaign) — production fix, commit `695f0ba9`
- D0029 / `tasks/todo/add-redis-token-bucket-partial-refill-integration-coverage.md` — the
  deferred real-Redis coverage, added 2026-09-06
- `tasks/pending/define-redis-rate-limiter-numeric-domain/define-redis-rate-limiter-numeric-domain.md`
  — canonical cross-caller numeric bounds
- `edgion-gateway/src/plugins/common/redis_rate_limiter/request_quota.lua`
- `edgion-tests/tests/token_bucket_partial_refill_redis.rs`
- `edgion-tests/tests/token_bucket_fractional_refill_redis.rs`

## Resolution references

- `D0029` — 2026-09-06.
- Fractional real-Redis execution coverage — 2026-09-09.
