# Stream Plugins

> ⚠️ **Breaking change (v0.1.0 pre-release)**
>
> `TCPRoute`, `TLSRoute`, and `UDPRoute` can only use `EdgionStreamPlugins` in the route namespace. Before upgrading, create the plugin resource in that namespace and update the annotation to its local name. A cross-namespace reference denies new connections or UDP sessions even with a `ReferenceGrant`.

> **🔌 Edgion extension**
> 
> Stream plugins are connection-level (L4) plugins provided by the `EdgionStreamPlugins` CRD; they run before HTTP parsing and are not part of standard Gateway API.

Stream plugins apply access control to raw TCP/TLS connections or UDP sessions
before any payload is forwarded. Gateway-level attachments on Pingora `Service`
listeners run at the `ConnectionFilter` stage. UDPRoute attachments instead run
in the UDP proxy when a new source-address session is admitted.

## GatewayClass execution policy

`EdgionGatewayConfig.spec.pluginPolicy` controls whether named `stream/` and
`tlsRoute/` plugins may execute for a bound GatewayClass. `block` denies new
applicable connections or sessions; `bypass` skips the entry. Policy edits apply
to new admissions without restarting listeners. Established TCP/TLS connections
and UDP sessions keep their admitted behavior.

Before routing on a shared listener, every serving Gateway must have an
equivalent connection policy view; incompatible views deny new connections.
Route admission then uses the matched Gateway's class. See the
[plugin-policy guide](../../ops-guide/plugin-policy.md) for configuration and
missing/invalid-policy behavior.

## How attachment works

Create `EdgionStreamPlugins` in the route namespace and reference it with the
`edgion.io/edgion-stream-plugins` annotation. Routes accept `name` or
`namespace/name` with the route’s own namespace. On a Gateway, the same
annotation accepts only an unqualified `name`.

For TCPRoute, TLSRoute and UDPRoute, a foreign namespace, empty name after
`/` or extra slash sets `ResolvedRefs=False` on each Edgion parent status.
The reason is `InvalidStreamPluginsRef` unless a backend error takes priority.
This does not change `Accepted`. Correcting the annotation clears this error.
The check validates the reference syntax and namespace only. A missing local
plugin still denies new traffic even if `ResolvedRefs=True`.

```yaml
metadata:
  namespace: edgion-test
  annotations:
    edgion.io/edgion-stream-plugins: "tcp-ip-restriction-deny"
```

The same annotation works on `TCPRoute`, `TLSRoute`, `UDPRoute`, and at the
Gateway listener level, but attachment lifecycle differs by protocol. On
`UDPRoute`, only the connection-context runtime (`spec.plugins`) runs, once when
a new UDP session is admitted, because UDP has no TLS handshake. A Gateway-level
attachment does not cover a UDP listener because UDP listeners do not use
Pingora's `Service` or listener `ConnectionFilter`; attach the resource directly
to `UDPRoute` instead. TLSRoute executes only `spec.tlsRoutePlugins`; a nonempty
Stage-1-only resource fails closed. See the [TLSRoute stage contract](../../dev-guide/stream-plugin-development.md#tlsroute-stage-contract).

In both TLSRoute modes, an admitted connection records the first unavailable deny-list reason in its connection log. If a later plugin rejects the connection, the log records that denial.

## Supported plugins

| Type | Config object | Description |
|------|---------------|-------------|
| `IpRestriction` | IpList references | Ordered allow/deny references to central named IpList groups. |
| `GlobalConnectionIpRestriction` | inline config + optional `activeProfileRef` | Named reference-only `profiles` in the plugin; an optional `Selector` EdgionConfigData hot-swaps **which profile is active**. Center-managed and synced across Controllers. |
| `ConnectionRateLimit` | `config` object | Local and Redis limits per listener and source IP. Gateway attachments run before TLS; UDPRoute attachments apply to new-session admission. See the [ConnectionRateLimit section](#connectionratelimit-connection-and-udp-session-rate-limiting) below. |
| `ConnectionLimit` | `config` object | Caps **concurrent** connections (UDP: sessions) in the attachment scope. Gateway attachments close over-cap sockets before PROXY parsing and TLS. See the [ConnectionLimit section](#connectionlimit-concurrent-connection-cap) below. |

Each entry under `spec.plugins` has an optional `enable` flag (default `true`),
a `type`, and a `config` object.

### Choosing the client IP behind a load balancer

By default, connection policies use `DirectPeerIp`, the physical peer. To distinguish clients
behind the same load balancer, attach the resource to **TCPRoute** and set the following fields
to `RemoteIp` as needed.

| Plugin | Field |
|---|---|
| IpRestriction and GlobalConnectionIpRestriction | `config.ipSource` (applies to every profile) |
| ConnectionRateLimit | `config.perSourceIp.ipSource` (local and Redis source keys) |
| GeoIpLocation | `source` on each allow or deny rule |

```yaml
spec:
  plugins:
    - type: IpRestriction
      config:
        ipSource: RemoteIp
        allowRefs: [{name: office}]
```

TCPRoute uses the address accepted by the inbound PROXY policy. Without a supplied client
address it uses the socket peer. Restrict trusted sources to your load balancers. In required
mode, isolate the listener from untrusted clients that could supply a forged header.
Gateway listener filters run before parsing and UDPRoute has no PROXY client identity.
An active rule requiring `RemoteIp` at either location denies new connections or sessions
before any plugin runs, even when the resource itself is valid. Use separate attachments.
Review existing connection ACLs before upgrading because a previously ignored `ipSource`
now takes effect.

### `IpRestriction` config

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `allowRefs` | Array\<Object\> | none | Ordered IpList references. Each has `name` and an optional `namespace` that defaults to the plugin namespace. With any allow reference configured, the peer must match a usable allow list. |
| `denyRefs` | Array\<Object\> | none | Ordered IpList references. A match in any readable deny list takes precedence. The Gateway skips unavailable lists and observes recovery on the next snapshot. |
| `defaultAction` | Enum | `allow` | Action when no rule matches. Allowed values: `allow` \| `deny`. |

At least one of `allowRefs`/`denyRefs` must be nonempty. Removed inline `allow` or `deny` presence, including null/empty values, is invalid.

#### Group sub-fields

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | String | **Required** | Group name, unique within the referenced IpList (admin label only). |
| `cidrs` | Array\<String\> | **Required** | CIDR strings or bare IPs (bare IPs become `/32` or `/128`). |
| `description` | String | none | Optional human-readable note. |

Evaluation order: ordered `denyRefs` first, then ordered `allowRefs`, then `defaultAction`. Each source preserves its own longest-prefix matching; valid siblings remain usable when another source is unavailable. For raw TCP
a denied connection is simply closed (no protocol-level response exists at L4).

### `GlobalConnectionIpRestriction` config

This plugin owns named reference-only profiles (git-owned). IpList content changes are live; profile selection is separately supplied by an optional
`Selector` EdgionConfigData referenced via `activeProfileRef`.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enable` | Boolean | **Required** | Kill switch. `false` disables the plugin (all connections allowed). |
| `activeProfile` | String | **Required** | Default active profile name; must exist in `profiles`. |
| `profiles` | Map\<String, Object\> | **Required** | Named rule sets. Each profile is `{ defaultAction, allowRefs?, denyRefs? }` (same reference shape as `IpRestriction`). Each profile may also reference central IpLists via per-profile `allowRefs`/`denyRefs` (distinct from `activeProfileRef`, which selects which profile is active, not an IpList). |
| `description` | String | none | Optional human-readable note. |
| `activeProfileRef.name` | String | none | Optional. Name of a `Selector` EdgionConfigData that overrides which profile is active. |
| `activeProfileRef.namespace` | String | parent ESP namespace | Namespace of the Selector; inherited from the parent `EdgionStreamPlugins` if omitted. |

The referenced `Selector` carries only `active: <profileName>` (plus an optional
`description`). At connection time the effective profile is the selector's `active`
when it names one of the plugin's `profiles`; otherwise — selector absent, disabled,
wrong type, `active: null`, or an unknown profile name — the plugin falls back to the
inline `activeProfile` (**fail-to-base**). A selector can only switch among the
git-owned profiles; it can never inject rules or disable the plugin.

## Quick start (reference-only IpRestriction)

### Step 1: Define the plugin

```yaml
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: example-tcp-ip-restriction-allow-allow-1
  namespace: edgion-test
spec:
  data:
    type: IpList
    config:
      items:
      - name: allowed-clients
        cidrs:
        - 10.0.0.0/8
---
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: tcp-ip-restriction-allow
  namespace: edgion-test
spec:
  plugins:
  - type: IpRestriction
    config:
      defaultAction: deny
      allowRefs:
      - name: example-tcp-ip-restriction-allow-allow-1
        namespace: edgion-test
```

### Step 2: Reference it from the route

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: TCPRoute
metadata:
  name: redis-route
  namespace: edgion-test
  annotations:
    edgion.io/edgion-stream-plugins: "edgion-test/tcp-ip-restriction-allow"
spec:
  parentRefs:
    - name: stream-gateway
      sectionName: tcp-redis
  rules:
    - backendRefs:
        - name: redis-primary
          port: 6379
```

### Step 3: Apply

```bash
kubectl apply -f stream-plugins.yaml
kubectl apply -f tcp-route.yaml
```

Only clients in `10.0.0.0/8` can now reach the Redis service.

## Center-managed active profile (GlobalConnectionIpRestriction)

Author named reference-only profiles in the plugin and CIDR groups in IpLists (git-owned, reviewed). Then
let Center sync a small `Selector` EdgionConfigData that picks **which profile is
active** across multiple Controllers — without ever shipping the rules themselves.

```yaml
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: example-gcir-stream-allow-2
  namespace: edgion-test
spec:
  data:
    type: IpList
    config:
      items:
      - name: office
        cidrs:
        - 10.0.0.0/8
---
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: example-gcir-stream-allow-3
  namespace: edgion-test
spec:
  data:
    type: IpList
    config:
      items:
      - name: any
        cidrs:
        - 0.0.0.0/0
---
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: gcir-stream
  namespace: edgion-test
spec:
  plugins:
  - type: GlobalConnectionIpRestriction
    config:
      enable: true
      activeProfile: locked
      profiles:
        locked:
          defaultAction: deny
          allowRefs:
          - name: example-gcir-stream-allow-2
            namespace: edgion-test
        open:
          defaultAction: deny
          allowRefs:
          - name: example-gcir-stream-allow-3
            namespace: edgion-test
      activeProfileRef:
        name: gcir-active
---
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: gcir-active
  namespace: edgion-test
spec:
  enable: true
  data:
    type: Selector
    config:
      active: open
      description: temporarily widen access
---
apiVersion: gateway.networking.k8s.io/v1
kind: TCPRoute
metadata:
  name: gcir-route
  namespace: edgion-test
  annotations:
    edgion.io/edgion-stream-plugins: edgion-test/gcir-stream
spec:
  parentRefs:
  - name: stream-gateway
    sectionName: tcp-redis
  rules:
  - backendRefs:
    - name: redis-primary
      port: 6379
```

To widen or tighten access you switch `active` to a different **pre-authored**
profile; the selector cannot inject new rules or open everything — that must be a
reviewed profile in git. If the Selector is removed or names an unknown profile,
the plugin falls back to the inline `activeProfile` (`locked`).

## Sharing data across namespaces

Suppose a route in `app` needs an IP list maintained by the `security` team.
Create `common-policy` in `app` and authorize it to read the shared list via
`EdgionConfigData` visibility or a `ReferenceGrant`. The route references the
local `app/common-policy` resource.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: TCPRoute
metadata:
  name: app-route
  namespace: app
  annotations:
    edgion.io/edgion-stream-plugins: "app/common-policy"
spec:
  parentRefs:
    - name: stream-gateway
      sectionName: tcp-redis
  rules:
    - backendRefs:
        - name: redis-primary
          port: 6379
```

## Edge cases

### Same annotation on a UDPRoute

`UDPRoute` accepts the identical annotation. Only Stage-1 (`spec.plugins`) runs;
the IP check is evaluated on the first datagram of each session (fail-close), so
a denied client never establishes a session.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: UDPRoute
metadata:
  name: udp-route-with-plugins
  namespace: edgion-test
  annotations:
    edgion.io/edgion-stream-plugins: "edgion-test/udp-ip-restriction-deny"
spec:
  parentRefs:
    - name: stream-gateway
      sectionName: udp-plugins
  rules:
    - backendRefs:
        - name: udp-echo-backend
          port: 9300
```

### Deny a single host inside an allowed range

`deny` is evaluated before `allow`, so you can permit a broad CIDR while carving
out one address. Group names are arbitrary labels used only for organization.

```yaml
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: example-carve-out-allow-4
  namespace: edgion-test
spec:
  data:
    type: IpList
    config:
      items:
      - name: internal
        cidrs:
        - 10.0.0.0/8
---
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: example-carve-out-deny-5
  namespace: edgion-test
spec:
  data:
    type: IpList
    config:
      items:
      - name: quarantine
        cidrs:
        - 10.6.6.6/32
---
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: carve-out
  namespace: edgion-test
spec:
  plugins:
  - type: IpRestriction
    config:
      defaultAction: deny
      allowRefs:
      - name: example-carve-out-allow-4
        namespace: edgion-test
      denyRefs:
      - name: example-carve-out-deny-5
        namespace: edgion-test
```

## ConnectionRateLimit: connection and UDP session rate limiting

`ConnectionRateLimit` limits new connections by listener port, source IP, or both. When attached to a Gateway listener, checks run
**before** the TLS handshake. TCPRoute attachments run after route matching.
UDPRoute attachments run when the first datagram attempts to create a new
source-address session. They do not count packets on established sessions, and
a Gateway-level attachment does not cover a UDP listener.

### Choosing local and shared limits

Use `perSourceIp.mode: Local` to give each source an independent token bucket
in each Gateway process. For example, this configuration allows a burst of
10 connections per IP and 100 across the port, with continuous refill over
one second. No Redis service is needed.

```yaml
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata: { name: local-connections, namespace: edgion-test }
spec:
  plugins:
    - type: ConnectionRateLimit
      config:
        perListener: { rate: 100, interval: 1s }
        perSourceIp: { mode: Local, rate: 10, interval: 1s }
```

| `perSourceIp.mode` | Local bucket | Shared Redis quota |
|---|---|---|
| `Redis` (default) | No | Yes |
| `Local` | Yes | No |
| `LocalAndRedis` | Yes | Yes, with the same rate and interval |

Existing configurations without `mode` keep Redis-only source enforcement.
Upgrade the Controller and Gateways before enabling a new mode.
`perListener` always uses a local bucket when configured. Set its
`redisDistributed` to `true` to add a shared cap.

Local refill is calculated in whole milliseconds and rounded down to
thousandths of a token. Each nonzero refill discards the remaining fraction.
Frequent attempts on an exhausted bucket can delay the next admission,
especially for low rates.

Both local limits must pass before either spends a token. A local rejection
skips all Redis calls in this entry. Redis checks run in listener then source
order and stop on denial. `onRedisFailure: Allow` applies only to the failed
Redis check. In `Redis` mode that can leave a source without an individual cap.

Each entry and port can track **4,096 distinct local source IPs**. IPv4 and
its IPv4-mapped IPv6 form share a bucket. When full, the table reuses a slot
only after its bucket has completely refilled. Until then a new IP is denied,
even if it is a legitimate first-time client. Existing IPs retain their balances.
Consider the number of distinct sources during a refill interval, including
UDP sources. Shortening the interval does not immediately free slots for
inactive IPs. Their existing refill deadlines still apply until their next check.

The combined example below uses local `perListener` protection plus Redis
`perSourceIp` limits. Redis connection limiting remains an opt-in capability;
size it against the expected new-connection or UDP session-admission rate and
dependency latency.
The [Redis rate-limit upgrade notes](../http-route/filters/edgion-plugins/rate-limit-redis.md#key-configuration)
describe the shared server clock, counter reset, and Redis ACL commands.
For HTTP business quotas, prefer request-level limits: connection counts do
not represent request counts on persistent or multiplexed connections.

### Why `redisTimeout` is hard-capped at 1 s

For Gateway listener attachments, each Pingora accept task holds one accepted
socket while awaiting the filter. With Pingora's default one accept task per
listening FD, later connections queue in the kernel backlog during a Redis
wait. This bounds sockets undergoing filtering per accept task, but can reduce
new-connection throughput. A Redis connection pool or a higher process FD limit
does not remove this serialization. Existing established connections are not
directly blocked by this accept-loop wait.

`redisTimeout` defaults to `100ms` and is capped at `1s` **per Redis dimension**;
multiple dimensions or plugin entries can add their waits. Missing or unhealthy
Redis clients apply the failure policy immediately. Otherwise even fail-open
may wait until the call times out. Local filtering reduces Redis load but does
not remove the wait for connections that pass it. Pingora's
`listener_tasks_per_fd` controls accept parallelism; it is distinct from the
process FD limit and is not a `ConnectionRateLimit` field. Increasing parallelism
also increases concurrent Redis checks and needs workload validation. The
handshake timeout starts after filtering and does not bound this wait.

### Config fields

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `redisRef` | String | none | Required for `Redis` or `LocalAndRedis` source mode or distributed `perListener`. Redis LinkSys reference in `"namespace/name"` format. |
| `keyPrefix` | String | `edgion:crl:` | Prefix for Redis keys. Must be nonempty and end with `:`. |
| `algorithm` | Enum | `SlidingWindow` | Redis algorithm. Choose `SlidingWindow` \| `FixedWindow` \| `TokenBucket`. |
| `redisTimeout` | String | `"100ms"` | Deadline per Redis dimension, capped at `1s`. When exceeded, `onRedisFailure` applies. |
| `perListener` | Object | none | Per-listener rate limit with a local token-bucket backstop (available even when Redis is unreachable). |
| `perSourceIp` | Object | none | Per-source-IP rate limit. See the mode table above. |

**Bucket scope**. Each `EdgionStreamPlugins` entry has a stable identity
`<namespace>/<name>/#<index>`. Two different entries on one port have
independent local buckets and Redis keys, even when their settings match.
Gateways use the same identity for distributed counting. Reordering entries
can transfer a retained budget to a different policy. Keep names and positions
stable when budget continuity matters.

**Local budget on reload**: each listener port adopts an updated limit when a
connection or UDP session-admission attempt first reaches that entry with the
new configuration. Elapsed time is
credited at the previous rate before the change. Increasing `rate` adds only the
capacity difference; decreasing it caps the remaining balance. Changing only
Redis settings, including `keyPrefix`, does not reset the local budget. The same
entry and port retain their local state through disable/delete and re-enable/recreate
within one Gateway process; idle time accrues at the last activated local rate.

Each stored IP settles elapsed time at its previous rate on its next local
check, then adopts the latest active source limit for that port. Switching
off local checks does not discard previously spent tokens.

An in-flight admission keeps its original set of local checks, IP selector
and Redis settings. Each local check uses the latest limit activated for
that dimension on the port. For example, switching from `Redis` to `Local`
does not add a local IP check to an admission already using the Redis-only
configuration. A later Redis denial does not refund local tokens. Repeating the same resource at both listener and TCPRoute levels
still evaluates and consumes that entry at both levels.

#### `perSourceIp` / `perListener` sub-fields

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `rate` | Integer | **Required** | From 1 through 1,000,000. Locally, `rate` sets both burst capacity and the number of tokens replenished gradually over `interval`. Redis applies the configured algorithm. Each new TCP/TLS connection or UDP session-admission attempt costs one token. Established UDP session packets are free. |
| `interval` | String | **Required** | Refill period or Redis window in whole milliseconds from 100ms through 2,147,483,647ms, e.g. `"1s"`, `"1m"`. |
| `mode` | Enum | `Redis` | Source only. Choose `Local`, `Redis`, or `LocalAndRedis`. |
| `ipSource` | Enum | `DirectPeerIp` | Source only. `RemoteIp` is available only at TCPRoute admission. |
| `redisDistributed` | Boolean | `false` | (`perListener` only) When `true`, also enforces the cap fleet-wide via Redis in addition to the local gate. |
| `onRedisFailure` | Enum | `Allow` (`perSourceIp`) / `Deny` (`perListener`) | Behavior when Redis is unavailable or `redisTimeout` elapses. `Allow` = fail-open; `Deny` = fail-close. |

### Observability

Local IP exhaustion and table saturation both increment
`edgion_connection_rate_limit_rejected_total{dimension="source_ip",stage="local"}`.

The metric `edgion_connection_rate_limit_redis_failure_total` with labels
`dimension` (`listener` or `source_ip`) and `cause` (`unavailable` or
`runtime`) increments on every L4 Redis failure, regardless of the
`onRedisFailure` setting. This keeps fail-open behavior visible in Prometheus.

PromQL alert example:

```promql
rate(edgion_connection_rate_limit_redis_failure_total{dimension="source_ip"}[5m]) > 0
# Check the configured failure policy for this dimension
```

### Example

```yaml
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: conn-rate-limit
  namespace: edgion-test
spec:
  plugins:
    - type: ConnectionRateLimit
      config:
        redisRef: "edgion-test/shared-redis"
        algorithm: SlidingWindow
        redisTimeout: "200ms"     # default 100ms; hard-capped at 1s
        perListener:
          rate: 10000
          interval: "1s"
          redisDistributed: false
          # onRedisFailure: Deny  # default for perListener
        perSourceIp:
          rate: 50
          interval: "1s"
          # onRedisFailure: Allow # default for perSourceIp
```

This example uses Redis for `perSourceIp` by default. Create the `shared-redis` LinkSys in `edgion-test`.
To use a connector in another namespace, create a [ReferenceGrant](../../ops-guide/infrastructure/reference-grant.md#share-a-linksys-across-namespaces)
there allowing `EdgionStreamPlugins` from `edgion-test` to reference that connector.

Attach the plugin to a route.

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: TCPRoute
metadata:
  name: rate-limited-route
  namespace: edgion-test
  annotations:
    edgion.io/edgion-stream-plugins: "edgion-test/conn-rate-limit"
spec:
  parentRefs:
    - name: stream-gateway
      sectionName: tcp-app
  rules:
    - backendRefs:
        - name: app-service
          port: 8080
```

## ConnectionLimit: concurrent connection cap

`ConnectionRateLimit` bounds how fast new connections arrive; `ConnectionLimit`
bounds how many are open **at the same time**. Long-lived connections (idle
keep-alive, HTTP/2, WebSocket, SSE, slow clients) are what exhaust file
descriptors and memory, and only a concurrency cap bounds them.

```yaml
apiVersion: edgion.io/v1
kind: EdgionStreamPlugins
metadata:
  name: conn-limit
  namespace: edgion-test
spec:
  plugins:
    - type: ConnectionLimit
      config:
        maxConnections: 10000
        perSourceIp:
          maxConnections: 100
```

Attach this example to a Gateway to allow up to 10,000 live sockets per
physical listener and up to 100 tracked sockets from each direct peer IP.
You can omit either limit. Set at least one, with each value between 1 and
10,000,000 inclusive. Without an attachment neither limit applies.

The top-level `maxConnections` counts all sources together.

| Attachment | Counts | When an over-cap connection is closed |
|---|---|---|
| Gateway annotation | Live sockets on **each** physical listener of that Gateway (the value is per listener, not per Gateway). UDP listeners do not run Gateway attachments. | At accept, before PROXY protocol parsing and the TLS handshake. |
| TCPRoute annotation | Connections in that TCP listener's route stage, held for the whole relay. | After route matching, before the backend is dialed. |
| UDPRoute annotation | Sessions of that UDP listener, held until the session is retired. | When a new source address would create a session. |

An aggregate-only resource may be attached to a Gateway and to a TCPRoute. Each layer
counts independently. Each count belongs to the listener, which is created once
at startup, so a config change neither resets nor double-counts it, and lowering
`maxConnections` never closes existing connections; it only rejects new ones
until the count drops below the cap.

The physical listener and admission stage determine the counting scope.

- The route-stage count belongs to the **listener**, not to one route. It
  includes every connection in that listener's route stage, including relays
  still open from a route that served the listener before a config change. A
  new route with a lower cap rejects new connections until those relays end.
- A TCPRoute or UDPRoute attached to several listeners is capped separately on
  each listener.
- Separate physical listeners count independently, even when they reference
  the same policy. Gateways sharing a physical listener share its count.

### Per-source concurrency on a Gateway

`perSourceIp.maxConnections` applies locally to each TCP-based listener in
each Gateway process. Use a separate aggregate-only policy for TCPRoute or
UDPRoute. An active source cap on either route causes the Gateway to **deny
all new connections or sessions** at that stage, even if the plugin resource
itself passed field validation. Only `maxConnections` is supported inside
`perSourceIp`. Do not set `ipSource` or `mode` here.

- The key is `DirectPeerIp` before PROXY processing. IPv4 and its IPv4-mapped
  IPv6 form share one limit. Clients behind one proxy or NAT can all appear as
  a single peer. Size the limit for the combined traffic from that address.
- Only sockets arriving while the cap is active are tracked. Lowering the cap
  leaves live sockets open. Disabling or removing the cap allows new sockets
  without tracking them. Re-enabling it counts previously tracked sockets that
  remain open. Sockets opened before activation or during a gap stay untracked,
  so the actual total for one peer can temporarily exceed the configured value.
- Each listener tracks at most 65,536 distinct live peer IPs, including
  admissions in progress. At capacity it rejects unseen IPs while the cap is
  active. Existing peers still use their limits. Closing the last tracked
  socket for a peer frees its entry. Keep an aggregate cap for total capacity.

Notes:

- Put `ConnectionLimit` **first** in `plugins`, so an over-cap connection is
  rejected before costlier entries (for example a Redis-backed
  `ConnectionRateLimit`) run. Placed after `ConnectionRateLimit`, over-cap
  reconnects first spend rate tokens (including per-source budgets) and wait for
  a Redis round trip before being denied; on a Gateway attachment that wait
  happens in the listener's serial accept loop and delays later connections. A
  connection waiting in an earlier entry is already counted.
- The cap counts downstream sockets. One HTTP/2 connection can carry many
  streams and upstream connections; memory-based protection is separate.
- L4 load balancer or kubelet TCP probes aimed at a capped listener fail while
  it is at the cap. Admin, probe and metrics ports are not counted.
- Retiring a UDP session wakes its upstream receiver. The slot becomes available
  when the last task holding that session releases it.
- UDP source addresses can be spoofed: one datagram per spoofed source creates a
  session that holds a slot until the session times out (60 s). A UDPRoute
  `ConnectionLimit` can therefore be filled by a few spoofed datagrams, denying
  new legitimate clients. It bounds resource use; it does not defend against
  spoofed-source floods.
- `pluginPolicy` applies as usual: `Block` of `stream/ConnectionLimit` fails the
  attachment closed, `Bypass` removes the cap.
- Gateway listener rejections for either cap increment
  `edgion_downstream_connections_rejected_total{reason="listener"}`.
  They happen before protocol processing, so there is no access log entry.
- TCPRoute and UDPRoute rejections for exceeding the aggregate cap increment
  `edgion_downstream_connections_rejected_total{reason="route"}`.
  When enabled, TCP/UDP access logs record `stream plugin policy denied`.
  Each UDP datagram denied while attempting to create a session counts separately.

For a process-wide cap across all listeners, set
[`server.max_downstream_connections`](../../ops-guide/configuration/gateway-config.md)
in the gateway configuration.

## Troubleshooting

### Plugin not taking effect

1. Confirm the plugin resource exists:
   ```bash
   kubectl get edgionstreamplugins -A
   ```
2. Check the resource name and verify that any explicit namespace matches the route namespace.
   ```bash
   kubectl get tcproute <name> -o yaml | grep -A2 annotations
   ```
3. Check the Gateway logs:
   ```bash
   kubectl logs <gateway-pod> | grep -i "stream plugin"
   ```

### Connection refused unexpectedly

`deny` wins over `allow`, and `defaultAction: deny` rejects anything not listed.
Verify your client IP falls inside an `allow` group's `cidrs` and is not caught
by a `deny` group.
