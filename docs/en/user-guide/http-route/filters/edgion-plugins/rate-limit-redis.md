# RateLimitRedis Plugin

> **🔌 Edgion extension**
> 
> RateLimitRedis is a Redis-backed cluster-wide precise rate limiting plugin provided by the `EdgionPlugins` CRD and is not part of the standard Gateway API.

## What is RateLimitRedis?

The [RateLimitLocal plugin](rate-limit-local.md) uses an in-process Count-Min Sketch algorithm with nanosecond latency, but each gateway instance counts independently — in multi-replica deployments, the effective total throughput is the configured rate multiplied by the number of instances. RateLimitRedis uses Redis to enforce **precise** cluster-wide rate limits: all instances share the same Redis counter, so the configured rate is the actual rate for the entire cluster.

## Independent quotas

Each quota selects its own existing KeyGet sources, cost and policies. A composite
`key: [tenant, user]` creates one bucket; tenant-wide and per-user limits require
two quotas. Resolve trusted identity into ctx before limiting. Header, cookie
and query identities retain their client-controlled semantics. Missing all key
sources uses defaultKey/onKeyMiss; partial composites retain positional missing
markers. Allow skips only that quota.

Within a quota, Redis evaluates all policies at the same server timestamp and
charges the request only if all pass. Quotas run sequentially under one
deadline. A later quota rejection or Redis failure
retains earlier debits; timeout may leave an uncertain committed debit. There is
no cross-quota transaction, refund or automatic debit retry. All-skipped requests
proceed without Redis or quota headers. Stable quota names preserve counters when
reordered; renamed quotas use new counters. Policies are identified by position
and algorithm within the quota.

### RateLimitLocal vs. RateLimitRedis

| Feature | RateLimitLocal | RateLimitRedis |
|---------|-----------|----------------|
| Implementation | In-process Count-Min Sketch | Redis Lua scripts (atomic) |
| Latency | Nanoseconds | 0.1–1 ms (network RTT) |
| Accuracy | Approximate (CMS error) | Exact |
| Scope | Per-instance | Cluster-wide |
| External dependency | none | Requires Redis |
| On Redis failure | N/A | Configurable: Allow / Deny |
| Use case | High throughput, tolerates approximation | Exact quotas, cluster-wide enforcement |

## Quick Start

### Simplest Configuration

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: api-with-redis-limit
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  hostnames:
    - "api.example.com"
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: redis-rate-limit
      backendRefs:
        - name: backend-service
          port: 8080
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: redis-rate-limit
  namespace: production
spec:
  requestPlugins:
    - type: RateLimitRedis
      config:
        redisRef: "production/shared-redis"
        quotas:
          - name: default
            key:
              - type: remoteIp
            policies:
              - rate: 100
                interval: "1s"
```

### Prerequisites

Create the [Redis connector](../../../../ops-guide/infrastructure/connectors.md) first and set `redisRef` to its `namespace/name`.
For a cross-namespace reference, the connector owner must create a [ReferenceGrant](../../../../ops-guide/infrastructure/reference-grant.md#share-a-linksys-across-namespaces) in the connector's namespace allowing `EdgionPlugins` from the plugin's namespace to reference that connector.
`onRedisFailure: Allow` does not apply to a missing grant.

### Default Behavior

- Rate limits by client IP by default
- Default algorithm is SlidingWindow
- Redis failure defaults to allowing requests (fail-open)
- Returns `X-RateLimit-Limit` and `X-RateLimit-Remaining` response headers by default; `X-RateLimit-Reset` is only emitted on rejection (429) responses (see HeaderNames below)
- Default reject status code is 429

---

## Configuration Parameters

### Basic Parameters

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `redisRef` | String | — (required) | Redis LinkSys resource reference in `"namespace/name"` format. Only alphanumeric characters, `-`, and `_` are allowed |
| `quotas` | Array<Object> | required | 1–16 independently named quotas; at most 64 policies in the entry. Every active quota must pass |
| `quotas[].name` | String | required | Unique ASCII name of 1–32 letters, digits, `.`, `_`, or `-`; stable across reordering |
| `responseQuota` | String | first checked quota | Select success headers from this named quota; skipped selection emits no quota headers. Denial headers always use the denying quota |
| `quotas[].policies` | Array\<Object\> | — (required) | Rate limiting policy list. At least 1, maximum 10. See Policy Configuration below |
| `quotas[].key` | Array\<Object\> | `[{type: remoteIp}]` | Rate limiting dimensions. Multiple values are length-prefixed and joined with `_` before hashing. See Key Configuration below |
| `quotas[].onKeyMiss` | Enum | `Allow` | Behavior when key cannot be extracted. Values: `Allow` \| `Deny` |
| `quotas[].defaultKey` | String | none | Default key value when extraction fails, takes precedence over `onKeyMiss` |
| `rejectStatus` | Integer | `429` | Final HTTP status code on rejection (200–599) |
| `rejectMessage` | String | none | JSON response body on rejection |
| `showLimitHeaders` | Boolean | `true` | Whether to return rate limit response headers |
| `headerNames` | Object | none | Custom response header names. See HeaderNames Configuration below |

### Redis Parameters

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `onRedisFailure` | Enum | `Allow` | Policy applied when Redis is unavailable **or** when `requestTimeout` elapses. Covers both (a) Redis detectably down — fast-eject with zero I/O, and (b) Redis healthy but slow/erroring — bounded wait then give up. Both cases route through this single policy. Values: `Allow` (fail-open) \| `Deny` (fail-close) |
| `requestTimeout` | String | unset | Required for multiple quotas; optional for one quota. Wall-clock deadline for all Redis checks (e.g. `"500ms"`). When unset, no aggregate timeout is applied; the per-command timeout from the LinkSys Redis CRD still applies. When set and the deadline elapses, `onRedisFailure` applies |
| `keyPrefix` | String | `"edgion:rl:"` | Redis key prefix. Must end with `:` and contain only printable ASCII characters |
| `maxKeyLen` | Integer | `4096` | Maximum identity length in bytes before hashing (64–65536) |

### Advanced Parameters

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `quotas[].cost` | Integer | `1` | Request cost units for weighted rate limiting, from 1 through 1,000,000. `cost: 5` means each request consumes 5 units of the quota |

---

### Policy Sub-fields

Each entry in the `policies` array contains:

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `rate` | Integer | — (required) | Maximum requests (or cost units) allowed per interval, from 1 through 1,000,000 |
| `interval` | String | — (required) | Whole-millisecond time window from 100ms through 2,147,483,647ms, e.g. `"1s"`, `"1m"`, `"1h"`, `"24h"`, or combined like `"1h30m"` |
| `algorithm` | Enum | `SlidingWindow` | Rate limiting algorithm. See algorithm table below |

#### Algorithm Reference

| Value | Description |
|-------|-------------|
| `SlidingWindow` | **Sliding window** (default). Weighted average of current and previous fixed windows. Prevents boundary bursts. Best accuracy/performance balance |
| `FixedWindow` | **Fixed window**. Simplest approach. Counter resets at each window boundary. Susceptible to boundary bursts |
| `TokenBucket` | **Token bucket**. Allows controlled bursts up to bucket capacity (= rate). Suitable for scenarios where short-term bursts are acceptable |

One Redis operation evaluates all policies in a quota. A denial leaves that
quota's request cost uncharged. Token buckets can still record earned refill.
During configuration rollout, each fixed-window policy position can retain up
to four live interval counters. Redis denies requests using a fifth interval
until an older counter expires.

---

### Key Configuration

Identical to the [RateLimitLocal plugin](rate-limit-local.md). Supported key types:

| type | Requires `name` | Description |
|------|-----------------|-------------|
| `remoteIp` | No | Resolved client IP address |
| `directPeerIp` | No | Physical transport peer IP before PROXY, RealIp, or forwarded-header processing |
| `host` | No | Entry-time request authority, normalized by stripping an unambiguous port and trailing dot and converting ASCII letters to lowercase |
| `header` | Yes | Value of a specific request header |
| `cookie` | Yes | Value of a specific cookie |
| `query` | Yes | Value of a specific query parameter |
| `path` | No | Request path |
| `method` | No | HTTP method |
| `ctx` | Yes | Context variable set by another plugin |
| `remoteIpAndPath` | No | Combined resolved client IP and path |
| `requestPath` | No | Entry-time raw request path before plugin rewrites |

Example of combining multiple keys:

```yaml
key:
  - type: directPeerIp
  - type: host
  - type: header
    name: "X-API-Key"
```

Use `directPeerIp` when the policy means the physical peer that connected to Edgion. Use
`remoteIp` only when the deployment intentionally treats trusted PROXY protocol or RealIp/XFF
processing as the client identity boundary. The two values are deliberately distinct.

`host` uses the same frozen, canonical authority snapshot used for route selection. It covers an
absolute-form URI authority, HTTP/1 Host, and HTTP/2 `:authority`; a plugin that later rewrites Host
does not move the request into a different rate-limit bucket.

Redis stores one bucket per quota and resolved identity. The key uses the
configured prefix and scoped quota name, followed by `quota-v2:` and a SHA-256
digest of the scope and resolved identity. Composite identities use length-prefixed
components, and `maxKeyLen` bounds the identity before hashing.

When upgrading from the per-policy key layout, Redis-backed HTTP, GraphQL,
connection and DSL rate limits start with new counters. Gateways on the old and
new layouts use separate counters while both versions serve traffic. For Redis
ACLs restricted to rate-limit commands, allow `EVALSHA`, `EVAL`, `TIME`,
`GETRANGE`, `EXISTS`, and `SET` on the applicable keys.

`{pluginScope}` identifies the plugin entry that owns the bucket: `<namespace>/<name>/<alias>` for the EdgionPlugins resource this plugin is declared in, or `<namespace>/<name>/#<index>` when the entry has no `alias`. Every Gateway instance derives the same string from the same resource, so cluster-wide counting is unaffected — but two unrelated EdgionPlugins resources can no longer index the same buckets, even when their `keyPrefix` and `key` sources are identical. Without it, a client that controls one plugin's key source could craft a value matching another plugin's composed key, and — more commonly — two default-configured plugins would silently share one set of per-IP buckets. Renaming the resource or its `alias`, or reordering unaliased entries, moves the plugin to a fresh namespace and restarts its counters; set an `alias` to pin the scope across reordering. An alias must be unique within its stage array: a duplicate sets `Accepted=False` on the resource, and the Gateway additionally drops the repeated alias so that entry falls back to its `#<index>` scope — a duplicate can never merge two entries' buckets.

Multiple routes referencing the **same** EdgionPlugins resource share one limiter — that is how a rate limit is shared across routes, and it matches the in-memory `RateLimitLocal`, whose counter is likewise shared per resource. Two *different* resources can no longer share a bucket by construction: to share a quota across routes, point them at one resource rather than duplicating the configuration.

Omitting `key` applies the default `[{type: remoteIp}]`. An explicitly empty `key: []` means "one global bucket": every request composes to the same empty key and is still rate limited — it is not treated as a key extraction failure, so `onKeyMiss` / `defaultKey` do not apply to it.

For a composite key, a missing component is encoded as a `-` slot as long as at least one other
component resolves. `onKeyMiss` applies only when every configured source is missing. If a header
or cookie must be present, enforce that requirement with a deny-capable plugin such as
[RequestRestriction](request-restriction.md) or
[RequestAccessPolicy](request-access-policy.md) before RateLimitRedis. A RateLimitRedis run
condition only selects traffic to count; when it does not match, the limiter is skipped and the
request continues. `onKeyMiss: Deny` alone does not require every component.

Use stable, bounded-cardinality identifiers as descriptors and keep raw
credentials in the authentication layer. `maxKeyLen` limits
the input to the digest. The number of active buckets depends on how many distinct
identities the descriptors produce, including client-controlled values.

---

### HeaderNames Sub-fields

Customize rate limit response header names. Only explicitly configured fields appear in responses.

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `limit` | String | none | Rate limit header name (default: `X-RateLimit-Limit`) |
| `remaining` | String | none | Remaining quota header name (default: `X-RateLimit-Remaining`) |
| `reset` | String | none | Window reset time header name (default: `X-RateLimit-Reset`). Only emitted on rejection (429) responses — the Redis Lua scripts do not return a window-reset timestamp for allowed requests |
| `retryIn` | String | none | Human-readable retry time (e.g., `"1.5s"`) |

The plugin reserves `Retry-After` for its built-in retry delay in whole seconds.
None of the four fields may use that name in any letter case. To expose a
human-readable duration such as `500ms`, set `retryIn: X-Retry-In`.

Each configured name must be a valid HTTP header field name of at most 256 bytes.
Names must be unique case-insensitively and cannot use HTTP framing or hop-by-hop
fields such as `Content-Length`, `Transfer-Encoding`, `Connection`, `TE`, or
`Upgrade`. An empty string is treated as omitted. Invalid `headerNames` are
reported as `Accepted=False`, and the Gateway seals the affected plugin chain
fail-closed.

---

## Common Configuration Scenarios

### 1. Simple Cluster Rate Limiting (Single Policy by IP)

Limit each IP to 100 requests per second cluster-wide, with all gateway instances sharing the same counter.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: api-cluster-limit
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  hostnames:
    - "api.example.com"
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: cluster-rate-limit
      backendRefs:
        - name: backend-service
          port: 8080
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: cluster-rate-limit
  namespace: production
spec:
  requestPlugins:
    - type: RateLimitRedis
      config:
        redisRef: "production/shared-redis"
        quotas:
          - name: default
            key:
              - type: remoteIp
            policies:
              - rate: 100
                interval: "1s"
                algorithm: SlidingWindow
```

### 2. Multi-Policy Rate Limiting (Burst + Hourly Quota)

Limit the same API key to 50 requests per second and 5000 per hour. A request
rejected by the per-second limit consumes no hourly quota.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: api-multi-policy
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  hostnames:
    - "api.example.com"
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /v1
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: multi-policy-limit
      backendRefs:
        - name: backend-service
          port: 8080
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: multi-policy-limit
  namespace: production
spec:
  requestPlugins:
    - type: RateLimitRedis
      config:
        redisRef: "production/shared-redis"
        rejectMessage: '{"error":"rate limit exceeded","code":"RATE_LIMIT"}'
        quotas:
          - name: default
            key:
              - type: header
                name: "X-API-Key"
            onKeyMiss: Deny
            policies:
              - rate: 50
                interval: "1s"
                algorithm: SlidingWindow
              - rate: 5000
                interval: "1h"
                algorithm: FixedWindow
```

### 3. High-Security — Deny on Redis Failure

For paid APIs or security-sensitive endpoints, configure `onRedisFailure: Deny` to ensure no excess requests are allowed when Redis is unavailable.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: secure-api
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  hostnames:
    - "secure-api.example.com"
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /premium
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: secure-redis-limit
      backendRefs:
        - name: premium-service
          port: 8080
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: secure-redis-limit
  namespace: production
spec:
  requestPlugins:
    - type: RateLimitRedis
      config:
        redisRef: "production/ha-redis"
        onRedisFailure: Deny
        keyPrefix: "premium:rl:"
        showLimitHeaders: true
        headerNames:
          limit: "X-Premium-Limit"
          remaining: "X-Premium-Remaining"
          retryIn: "X-Retry-After"
        quotas:
          - name: default
            key:
              - type: header
                name: "Authorization"
            onKeyMiss: Deny
            policies:
              - rate: 1000
                interval: "1m"
                algorithm: TokenBucket
```

### 4. Conditional Global Policy with a Composite Bucket

The plugin entry can select requests with shared conditions and then count them with a separate
composite descriptor. This example limits each physical peer + normalized host + tenant header for
only `/v1/expensive` requests. A missing tenant header is counted in the composite `-` bucket; if
the header is mandatory, reject it separately before this limiter.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: expensive-api-limit
  namespace: production
spec:
  requestPlugins:
    - type: RateLimitRedis
      alias: expensive-api
      conditions:
        run:
          allOf:
            - type: keyMatch
              key:
                type: host
              values: ["api.example.com"]
            - type: keyMatch
              key:
                type: path
              regex: ["^/v1/expensive(?:/|$)"]
      config:
        redisRef: "production/shared-redis"
        onRedisFailure: Deny
        quotas:
          - name: default
            key:
              - type: directPeerIp
              - type: host
              - type: header
                name: X-Tenant-ID
            onKeyMiss: Deny
            policies:
              - rate: 30
                interval: 1m
                algorithm: SlidingWindow
---
apiVersion: edgion.io/v1
kind: EdgionGatewayConfig
metadata:
  name: production-gateway
spec:
  globalPluginsRef:
    - name: expensive-api-limit
      namespace: production
```

`globalPluginsRef` runs before route-level plugins for every request handled under that Gateway
configuration; the entry's `conditions.run` narrows which requests consume quota.

Do not use a client-controlled `keyExist` run condition to enforce a required field: a false run
condition skips the limiter and allows processing to continue. Required-field rejection belongs in
a preceding deny-capable policy.

For one quota shared by every selected request, replace the composite list with an explicitly empty
list:

```yaml
key: []
```

The empty descriptor is still namespaced by the owning plugin resource and entry alias, so unrelated
plugin entries do not accidentally share the bucket.

---

## FAQ

### Q1: What is the format of `redisRef`?

**A**: The format is `"namespace/name"`, referring to a `LinkSys` Redis connector. For example: `"default/shared-redis"`. Each segment (namespace and name) may contain only alphanumeric characters, `-`, and `_` — no special characters or extra separators. The reference must resolve to an existing LinkSys; see [Infrastructure Connectors](../../../../ops-guide/infrastructure/connectors.md).

### Q2: What is the minimum `interval`?

**A**: The minimum interval is 100 ms. Intervals below 100 ms are rejected during validation, because very small windows cause frequent Redis writes that can overwhelm the Redis cluster. For extremely high-frequency rate limiting, use the [RateLimitLocal plugin](rate-limit-local.md) (in-process, nanosecond latency).

### Q3: Are multiple policies "OR" or "AND" logic?

**A**: **AND** logic. The quota charges the request when all its policies pass.

### Q4: Why must `keyPrefix` end with `:`?

**A**: This follows Redis key naming conventions and clearly separates namespace segments in Redis key strings. The default `"edgion:rl:"` already conforms. If you omit the trailing `:` in a custom prefix, validation will return an error.

### Q5: Can RateLimitRedis and RateLimitLocal be used on the same route simultaneously?

**A**: Yes. Both plugins work independently; a request must pass both to reach the backend. A common pattern: RateLimitLocal first for coarse-grained local burst protection (fast, nanosecond-level), followed by RateLimitRedis for precise cluster-wide quota management.

---

## Related Documentation

- [RateLimitLocal Plugin](rate-limit-local.md) — In-process approximate rate limiting (high performance, low latency)
- [Infrastructure Connectors](../../../../ops-guide/infrastructure/connectors.md) — Defining the Redis `LinkSys` referenced by `redisRef`
- [IpRestriction Plugin](ip-restriction.md) — IP-based access control
- [KeyAuth Plugin](key-auth.md) — API Key authentication
- [JwtAuth Plugin](jwt-auth.md) — JWT authentication
## Local allowance before Redis overflow admission

Use a preceding `RateLimitLocal` to admit normal traffic locally and call Redis only
after its allowance is exceeded. Both entries must belong to the same
`EdgionPlugins.requestPlugins` array. This example requires a Redis LinkSys named
`redis` in namespace `default`:

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: local-with-overflow
  namespace: default
spec:
  requestPlugins:
    - alias: local-budget
      type: RateLimitLocal
      config:
        rate: 50
        interval: "1s"
        scope: Instance
        key: []
        onLimitExceeded: Continue
        showLimitHeaders: false
    - alias: overflow-budget
      type: RateLimitRedis
      conditions:
        run:
          allOf:
            - type: rateLimitExceeded
              pluginAlias: local-budget
      config:
        redisRef: default/redis
        onRedisFailure: Deny
        requestTimeout: "100ms"
        quotas:
          - name: default
            key: []
            policies:
              - algorithm: TokenBucket
                rate: 100
                interval: "1s"
```

Local passes skip Redis entirely. Local excess continues to Redis, which admits
or rejects against its supplemental budget. `key: []` aggregates all requests;
configure explicit keys in both entries for per-key budgets. If another plugin
changes key inputs between the entries, Redis uses the changed inputs.

With `scope: Instance`, each replica has its own local allowance; Redis is shared
only among instances using the same plugin-entry/policy identity. Adding replicas
adds local allowance, so this is not a fixed global 150-request ceiling. Existing
`scope: Cluster` instead computes each process's local threshold using instance
count and skew tolerance; it does not turn local counting into Redis accounting.
The local CMS counts excess attempts too. Redis's example bucket holds 100 tokens
and refills 100 per second, not a strict cap of 100 in every one-second window.

Keep `onRedisFailure: Deny` if supplemental enforcement must survive dependency
failure. Existing default `Allow` is unchanged and permits overflow when Redis
fails. A timeout may occur after Redis consumed capacity; requests are not retried
or refunded automatically.

The example disables local limit headers. Locally admitted requests have no Redis
quota headers; Redis supplies its own headers only when it runs. No combined
remaining quota is reported. Extra valid conditions or disabling the Redis entry
can intentionally bypass supplemental checking; `Continue` does not install a
mandatory fallback. See [condition reference rules](./conditions.md#ratelimitexceeded).

## Response header policy

Custom response names also retain the rate-limit-specific reserved-name restrictions.

[Response header policy](../gateway-api/response-header-modifier.md#response-header-policy).

IP predicates in shared plugin conditions accept `ipRefs` only. Put addresses in an IpList `items[].cidrs`; required condition dependencies are preflighted from one live Gateway snapshot. See the shared Conditions reference for availability and negation policy.
