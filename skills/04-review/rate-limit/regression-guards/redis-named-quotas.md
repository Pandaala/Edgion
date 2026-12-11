---
name: redis-named-quotas
description: Review named Redis quota identities, bounded preparation, aggregate checks, result ownership, and partial debits.
knowledge_type: regression-guards
---

# Named Redis quotas

## Contract and ownership

RateLimitRedis uses one typed quotas list, with existing KeyGet identity sources,
constant cost and RateLimitPolicy windows per quota. Flat legacy quota fields are
rejected. Controller validation and Gateway construction share Resources checks:
1–16 quotas, 1–10 policies per quota, at most64 policies overall, unique bounded
names and a valid responseQuota. Ordinary multiple quotas require an explicit
nonzero timeout. Failure defaults remain ordinary Allow and GraphQL Deny.

Resources owns schema, HTTP preparation owns session key access, and the
protocol-independent RedisRateLimiter owns Lua admission. HTTP, GraphQL, Stream,
and DSL use the same request-quota script. LinkSys supplies the Redis client.
AI token accounting uses its own operations in the shared executor.

Key semantics remain omitted remoteIp, explicit-empty global and partial-missing
positional composites. Key-miss Allow skips only its quota. Prepare identities
before Redis. Bound retained keys with canonical UTF-8 truncation and release
oversized backing allocations; SmallVec inline1 avoids an orchestration heap
allocation for a single quota. Retained key payload is at most16*maxKeyLen.

Cold prefixes include resource/entry identity and an unambiguous named quota
segment. Names survive reordering; renaming creates new counters. The Redis
key preserves that prefix and hashes the length-delimited scope and truncated
identity. Within the stored bucket, policy index and algorithm identify records.
Each fixed-window position retains up to four live interval variants so old
and new Gateway snapshots can alternate without evicting charged counters.
An unfamiliar fifth interval denies admission until a live variant expires.
Previous-format counters age out under their original TTL during the key change.

## Results, timeout and debit boundaries

Resolve one client Arc and sequentially check active quotas under one deadline.
Each quota gets one script call on a warm script cache, with the existing
within-quota result merge. Stop at first denial or dependency error. Intermediate checks must not
queue HTTP headers or write a response. Render once outside the timed data-only
future; release prepared keys before response awaits. The missing/unhealthy-client
early branch also drops prepared jobs before entering its failure policy. Keys
and any spilled job storage are no longer needed there; key extraction, client
lookup, diagnostics and failure-policy ordering remain unchanged.

Successful headers use the selected checked quota, or first checked quota when
not configured. Explicitly selected skipped quotas emit no headers. Denial uses
only the denied quota's aggregate result. Never mix units across independent
quotas. Dependency failure emits no partial-success quota headers; existing
failure policy owns the outcome.

## Atomic admission within a quota

`gw-plug3-03` exposed partial charges when the shared core executed and committed
each policy independently. A shorter window could reject while a longer sibling
window still spent the request's cost. A Gateway-provided timestamp also gave
replicas different window and refill calculations.

The shared `request_quota.lua` reads Redis TIME once, evaluates all policies,
and uses one SET with expiry to apply all charges. A denial spends no units
in that quota. Existing token buckets can record earned refill on denial.
Policy records have independent logical expirations, and the Redis key retains
live records through the greatest remaining expiry, bounded by twice the maximum
window. The one-key script is compatible with Redis Cluster routing. Test-only
clock injection uses the same script and state format.

A later independent quota can reject after an earlier quota has committed.
Timeout can leave an uncertain committed debit. The executor only falls back on
exact NOSCRIPT, and uncertain outcomes have no automatic debit retry or refund.

## Evidence and re-evaluation

Coverage includes Resources validation, Gateway preparation/memory tests, the
shared live suite's tenant/user checks and counter reorder, and GraphQL root
units/static/dynamic scenarios. These are historical coverage notes.

The `gw-plug3-03` fix passed 36 focused unit tests and seven integration tests on
isolated Redis 7.4.11. `redis_script_lifecycle` exercised concurrent weighted
admission, both policy orders, all three algorithms, independent expiry, rolling
fixed intervals, clock rollback, malformed state, and one TIME and SET for warm
admission. The Gateway integration test also checked cross-quota dependency
failure, timeout and response selection. A single-node Cluster smoke test checked
the Lua operation and scoped ACL commands. It did not exercise multi-node failover.

Re-review changed missing-source semantics, ownership across awaits, response
selection, defaults, namespaces, parallelism, client generation pinning, Lua
changes or transaction promises.

- [Current configuration contract](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/rate-limit-redis.md)
- [Resources schema](../../../../edgion-resources/src/resources/edgion_plugins/plugin_configs/rate_limit_redis.rs)
- [HTTP preparation/check/render](../../../../edgion-gateway/src/plugins/http/rate_limit_redis/plugin.rs)
- [Key composition contract](multi-source-key-composition-injective.md)
