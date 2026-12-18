# Gateway Configuration

edgion-gateway reads its configuration from a YAML file. The default path is `config/edgion-gateway.yaml`; use `--config-file` to specify a different location.

## Full Example

```yaml
# Working directory — all relative paths are resolved against this
# Priority: CLI --work-dir > env EDGION_WORK_DIR > this value > "."
work_dir: "."

gateway:
  server_addrs: ["http://127.0.0.1:12151"]  # Required: Controller gRPC address
  admin_listen: "127.0.0.1:12001"        # Admin API listen address (default: 127.0.0.1:12001, loopback-only)
  # probe_listen: "0.0.0.0:12000"        # Liveness/readiness probe port (default: 0.0.0.0:12000); binds 0.0.0.0 so kubelet can reach the pod IP
  # geoip:                               # MUST be nested under `gateway:` — a top-level `geoip:` key is
  #                                       # ignored with a startup ERROR log. See docs/en/ops-guide/gateway/geoip.md
  #   db_path: /var/lib/edgion/geoip/db.mmdb
  #   update_url: https://mirror.internal/geo.mmdb

# Unknown fields in this process YAML are ignored for rollout compatibility, but the Gateway
# emits a startup ERROR log with the full field path and action="ignored". Existing strict subtrees
# (including geoip, path_normalization, request_mirror, and access_log_options) still reject
# unknown fields and abort startup.

# ─── gRPC channel security (REQUIRED) ─────────────────────────────
# Omitting this section makes the Gateway REFUSE TO START. Pick exactly one of the
# three options below, and keep it consistent with the Controller's configuration.
#
# Option 1 — Kubernetes: the Controller's internal CA provisions the client cert.
# NOTE: on the GATEWAY, `auto_ca` alone is NOT enough — auto_ca implies mTLS, so the cert
# paths must also be set (the Gateway exits non-zero with "auto_ca=true but no cert paths
# are configured" otherwise). They point at the Secret the Controller provisions
# (`edgion-conf-sync-certs`), mounted at /etc/edgion/conf-sync-certs/ by the shipped
# manifests. Only the CONTROLLER may set a bare `auto_ca: true` (it mints its own identity
# in memory).
conf_sync_security:
  auto_ca: true
  active: primary
  certs:
    - name: primary
      cert: /etc/edgion/conf-sync-certs/client.crt
      key: /etc/edgion/conf-sync-certs/client.key
      ca: /etc/edgion/conf-sync-certs/ca.crt
#
# Option 2 — file-mode mTLS:
# conf_sync_security:
#   active: primary
#   certs:
#     - name: primary
#       cert: certs/grpc/client.crt   # Gateway client certificate (PEM)
#       key: certs/grpc/client.key    # Client private key (PEM)
#       ca: certs/grpc/ca.crt         # CA to verify Controller server certificate
#
# Option 3 — explicit plaintext opt-in (local dev / non-production only, logs ERROR):
# conf_sync_security:
#   active: insecure
#   certs:
#     - name: insecure
#       skip_tls: true

logging:
  # System logs only — does NOT affect business log paths
  log_dir: logs
  log_prefix: edgion-gateway
  log_level: info               # Module-level supported: info,edgion::core::gateway::routes=debug
  json_format: false
  console: true
  buffer_size: 10000

server:
  threads: 0                               # 0 = auto-detect CPU core count
  # downstream_tls_offload_threadpools: 2       # Optional, 1..=4
  # downstream_tls_offload_thread_per_pool: 2  # Optional, 1..=4; both fields required
  work_stealing: true                      # Enable Tokio work-stealing
  grace_period_seconds: 30                 # Wait for connections to drain on shutdown
  graceful_shutdown_timeout_seconds: 10    # Force-terminate after this timeout
  upstream_keepalive_pool_size: 128        # Upstream keepalive connection pool size
  # error_log: logs/pingora_error.log      # Pingora internal error log path

# ─── Business logs ────────────────────────────────────────────────
# Each log type has its own path; logging.log_dir does NOT affect these paths

access_log:
  enabled: true
  output:
    localFile:
      path: logs/edgion_access.log
      # queueSize: 80000                   # Default: cpu_cores × 10000
      # rotation:
      #   strategy: daily                  # daily | hourly | never | { size: 104857600 }
      #   maxFiles: 7
      #   checkIntervalSecs: 30

ssl_log:
  enabled: true
  output:
    localFile:
      path: logs/ssl.log

tcp_log:
  enabled: false
  output:
    localFile:
      path: logs/tcp_access.log

tls_log:
  enabled: true
  output:
    localFile:
      path: logs/tls_access.log

udp_log:
  enabled: false
  output:
    localFile:
      path: logs/udp_access.log

# ─── Rate limiting plugin ──────────────────────────────────────────

rate_limit_local:
  default_estimator_slots_k: 64   # CMS default precision (× 1K slots)
  max_estimator_slots_k: 1024     # CMS maximum precision cap
  gateway_instance_count: 1       # Cluster rate limiting: instance count (static fallback when no Controller push)

# ─── OIDC introspection TinyUFO limits ────────────────────────────

tiny_ufo_ttl_cache:
  default_max_entries: 1024
  default_max_logical_bytes: 4MiB

# LRU defaults, including the OIDC refresh-result cache.
lru_cache:
  default_capacity: 1024
  default_shards: 0

# ─── Log redaction (replace by default) ────────────────────────────

access_log_sensitive:
  mode: replace                   # off | replace | wrap
  # replace_with: "***"           # Replacement string when mode=replace
  # wrap_prefix: "<E>"            # Prefix when mode=wrap
  # wrap_suffix: "</E>"           # Suffix when mode=wrap
```

## Configuration Parameters

### gateway

The gateway uses a **three-port model**:

| Port | Default bind | Purpose |
|------|-------------|---------|
| Admin | `127.0.0.1:12001` | Admin API (`/configclient`, `/api/v1/server-info`, etc.) — loopback-only, never externally reachable |
| Probe | `0.0.0.0:12000` | Liveness and readiness only (`/health`, `/ready`) — binds all interfaces so kubelet can reach the pod IP |
| Metrics | `0.0.0.0:12090` | Prometheus metrics — independent listener, outward-facing |

The probe port is intentionally **not** added to the gateway Service; kubelet probes the pod IP directly on port 12000.

> **Breaking change for operators**: remote access to the gateway admin API (`/configclient`, `/api/v1/server-info`) via pod IP or a Kubernetes Service is removed. Use `kubectl port-forward pod/<gw-pod> 12001:12001` (targets the pod loopback) or `kubectl exec` instead. Do **not** use the gateway Service for this. `edgion-cli --target client` defaults to `localhost:12001` and is unaffected.

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `server_addrs` | `Array<String>` | **Required** | Controller conf_sync gRPC addresses, e.g. `["http://127.0.0.1:12151"]`. During recovery, a single address can be dialed again on a fresh connection. Multiple addresses also allow the Gateway to probe alternative Controllers. See [Controller failover](#controller-failover). `--server-addr` is repeatable on the CLI |
| `conf_sync_list_timeout` | Duration | `30s` | Total time to receive one complete resource List, including its body and trailers. The Gateway also waits at most 10 seconds for response headers after dispatch. If headers arrive within 10 seconds but a large snapshot exceeds the total deadline, increase this value. Use a positive duration such as `15s` or `1m`. On timeout the Gateway keeps published routes and retries after backoff. This startup setting applies only to List. |
| `admin_listen` | `String` | `127.0.0.1:12001` | Admin API listen address. Defaults to loopback (`127.0.0.1:12001`) — sensitive endpoints (`/configclient`, `/api/v1/server-info`) are not exposed cluster-wide. Access remotely via `kubectl port-forward pod/<name> 12001:12001`. |
| `admin_token` | `String` | — | Shared bearer token for the admin API (config-file fallback). Prefer the `EDGION_GATEWAY_ADMIN_TOKEN` env var in Kubernetes. Never serialized out, redacted in logs. See [Gateway admin API authentication](#gateway-admin-api-authentication). |
| `probe_listen` | `String` | `0.0.0.0:12000` | Liveness/readiness probe listen address. Binds all interfaces so kubelet can reach the pod IP. Serves only `/health` and `/ready`. Not included in the gateway Service. |
| `geoip` | `GeoIpConfig` | *(empty — no `db_path`)* | GeoIP database + updater settings, used by the `GeoIpLocation` plugin (HTTP `EdgionPlugin` and L4 `EdgionStreamPlugin`, one config shape). **Must be nested under `gateway:`** — see [GeoIP Restriction](../gateway/geoip.md) for the full field reference and required pitfalls. |
| `outbound_egress_blocked_cidrs` | `Array<String>` | `[]` (the shipped config files list cloud metadata endpoints) | Additional destination CIDRs rejected by Gateway backends and guarded outbound clients. Additive only; restart-only; an invalid entry fails startup. See [Outbound egress blocked CIDRs](#outbound-egress-blocked-cidrs). |

### Controller failover

With multiple `server_addrs`, the Gateway shuffles the list once and keeps one
active configuration-sync session. When that session fails, it probes candidates
on demand and switches only after a candidate answers `GetServerInfo` successfully.
It reuses the verified channel for synchronization. A reachable Controller that
cannot currently serve configuration is not selected: leader-only deployments
require the serving leader, while all-serve deployments may use any ready replica.
The Controller enforces this eligibility; a successful probe does not reserve its
leadership or guarantee that the following stream will succeed.

At startup the Gateway checks the gRPC URI syntax of every address in `server_addrs`.
With mTLS enabled, each host must also be a valid TLS server name, such as
`controller.example`, `127.0.0.1`, or `[::1]`. An invalid name such as
`bad..example` fails startup before the Gateway contacts any Controller.

With one address, a new Gateway waits two seconds after a failed startup probe
and retries the same address on a fresh connection. It makes up to 20 attempts,
including the first. Once a Controller answers `GetServerInfo` successfully,
the Gateway uses that connection for synchronization. This also lets a Service
direct the next attempt to a new leader.

The Gateway allows 10 seconds for each Controller TLS handshake. If it
expires, normal retry and failover apply. An established configuration
subscription can remain idle beyond this interval.

Unavailable candidates do not replace the installed channel. Recovery walks the
address list, including the original address, and backs off after complete failed
remote laps. Local certificate/channel preparation errors preserve the candidate
for retry. The Gateway continues using its existing configuration during recovery;
a new Gateway still needs its initial configuration before it can serve traffic.
In Kubernetes `leader-only` mode, the outgoing leader ends its configuration
streams. The Gateway can then dial the same leader Service address on a fresh
connection. During the handoff it keeps forwarding with the last applied
configuration. Each resource kind updates when synchronization with the new
leader supplies its snapshot. In `all-serve` mode a replica continues serving
its subscribers across a Lease transfer.

A normal renewal of the Gateway's conf_sync client certificate leaves healthy
connections and their Watch streams open. Every new TLS connection, including
a reconnect to the same Controller address, reads the certificate, key and CA
from the active paths. A valid replacement is used on that connection even if
the filesystem watcher missed the update. If the replacement is incomplete or
not yet valid, the Gateway can use its previously validated identity while it
is still valid. The next connection checks the files again. In-place renewal
requires the first PEM block in the active `ca` file to be the direct issuer
of the renewed client leaf. If that file trusts only a separate Controller CA,
stage the renewed credentials and restart Gateways one replica at a time.
See [Certificate Rotation](../infrastructure/mtls.md#certificate-rotation) for the per-replica check.

### System CA bundle (startup prerequisite)

`wellKnownCACertificates: System` (and an omitted CA) uses the OS CA bundle at a fixed
path: the first existing of `/etc/ssl/certs/ca-certificates.crt`, `/etc/pki/tls/certs/ca-bundle.crt` and `/etc/ssl/cert.pem`. There is no setting for it. The same file backs backend TLS and every
Gateway outbound client. The Gateway refuses to start when no such file exists, or when it
is not a regular file, exceeds 8 MiB, contains malformed PEM, has no usable certificate, or
cannot be loaded by BoringSSL. The shipped images and packages install `ca-certificates`;
a custom image must do the same. To trust a private CA, use `caCertificateRefs`
(BackendTLSPolicy, the resource, or the process-selected EGC `outboundTls`), which replaces
`System`. See [Backend TLS](../../user-guide/http-route/backends/backend-tls.md).

### Shared defaults and LinkSys admission

Set `gateway.link_sys_max_instances_per_kind` to 1–10000 (default 200).
The optional `gateway.shared_defaults_egc` selects a single EGC by name for
shared outbound TLS and ExternalName DNS. Restart after changing either key.
Omission uses built-in defaults. A missing selected object denies inherited
TLS and resets shared DNS. See [example and migration](edgion-gateway-config.md#shared-process-settings).

### Outbound egress blocked CIDRs

The Gateway checks each destination against its built-in policies. Loopback
(`127.0.0.0/8`, `::1`) follows the caller's loopback policy. Standard outbound
clients and backends reject link-local addresses (`169.254.0.0/16`,
`fe80::/10`), including the common metadata address `169.254.169.254`.

| Destination | Built-in policy |
|---|---|
| Shared IPv4 space (`100.64.0.0/10`) | Follows private-address blocking. Services may use these addresses as Pod backends. |
| Nonzero addresses in `0.0.0.0/8`, multicast `224.0.0.0/4`, reserved `240.0.0.0/4` (including limited broadcast) | Rejected as non-dialable. The all-zero address retains the caller's unspecified-address policy. |
| Well-known NAT64 prefix `64:ff9b::/96` and 6to4 prefix `2002::/16` | Require a globally reachable unicast IPv4 destination (NAT64) or tunnel endpoint (6to4). Eligible connections use the original IPv6 address. |

Use `gateway.outbound_egress_blocked_cidrs` to reject additional destinations,
such as vendor metadata addresses outside link-local space.

```yaml
gateway:
  outbound_egress_blocked_cidrs:
    - "100.100.100.200/32"     # Alibaba Cloud ECS instance metadata
    - "fd00:ec2::254/128"      # AWS EC2 instance metadata (IPv6)
    - "fd20:ce::254/128"       # Google Cloud metadata server (IPv6)
    - "fd00:c1::a9fe:a9fe/128" # Oracle Cloud instance metadata (IPv6)
    - "168.63.129.16/32"       # Azure platform endpoint (WireServer)
```

- **Defaults**: the code default (key omitted) is an empty list. The shipped config files
  (`config/edgion-gateway.yaml`, the Kubernetes ConfigMap and the standalone packages) list
  the endpoints above. Remove an entry only when that address is a legitimate destination
  in your network; vendors whose metadata service uses `169.254.169.254` or another
  link-local address are already covered by the built-in block.
- **Precedence**: native and IPv4-mapped loopback and link-local addresses keep the caller's
  existing rules even when a CIDR covers them. For example, listing `127.0.0.0/8` preserves
  the backend's `allowLoopbackUpstream` exception. For every other address class, a matching
  CIDR rejects the destination regardless of the private-address or loopback settings.
- **Scope**: the list applies to HTTP/gRPC and L4 backends, RequestMirror, DirectEndpoint,
  AllEndpointStatus, active health probes, and guarded outbound clients including webhooks,
  ForwardAuth, OIDC, AI providers, DSL HTTP calls, Wasm callouts and downloads, GeoIP and
  HTTP DNS. The Gateway filters DNS-derived Service endpoints before load balancing,
  including Controller-published DNS slices. The Controller does not read this setting.
  Kafka broker connections use the SDK's dialer. Elasticsearch LinkSys uses its own
  client configuration. Use network-level egress controls for those two connectors.
- **Format**: each entry uses `address/prefix` notation (a bare address is rejected); an
  IPv4-mapped IPv6 destination matches the IPv4 entry. For well-known NAT64 and 6to4,
  an entry can match either the original IPv6 address or the embedded IPv4 address. An invalid entry fails startup.
  Changes require a Gateway restart; there is no environment variable or CLI flag.
- **Observability**: HTTP backend address admission can record the access-log diagnostic
  `BackendAddrBlockedCidrNotAllowed` for a list match or `BackendAddrNonDialable` for a built-in non-dialable destination. L4 routes use their existing unsafe-upstream
  status. DNS answers discarded before endpoint selection do not produce a request
  diagnostic. The observed egress resolver increments
  `edgion_outbound_egress_blocked_total{reason="blocked_cidr"}` for each matching
  address it drops, and uses `reason="non_dialable"` for a built-in non-dialable rejection. A managed outbound URL rejected by its IP-literal backend check
  does not increment that counter.

This is defense in depth. A Kubernetes `NetworkPolicy` (or host firewall) egress deny for
these addresses remains the primary control.

### Gateway admin API authentication

The admin API (`gateway.admin_listen`, default `127.0.0.1:12001`) is protected by a
**static bearer token**. Every admin route — including the integration-testing /
destructive routes — requires `Authorization: Bearer <token>`. The probe port
(`:12000`, `/health` `/ready`) is intentionally left auth-free.

**Configuring the token (highest precedence first):**

1. **`EDGION_GATEWAY_ADMIN_TOKEN` env var** — recommended for Kubernetes. Injected
   from the `edgion-gateway-admin-credentials` Secret (key `token`) via
   `secretKeyRef`. `deploy.sh` creates this Secret idempotently with a random value
   (`openssl rand -hex 32`); an existing Secret is left untouched.
2. **`gateway.admin_token` config-file field** — fallback for a Secret-mounted
   config file only. It is never serialized out and is redacted in `Debug` / logs.

**Reading the token** (for `edgion-cli` or `curl`):

```bash
kubectl -n <ns> get secret edgion-gateway-admin-credentials \
  -o jsonpath='{.data.token}' | base64 -d
```

```bash
curl -H "Authorization: Bearer $(kubectl -n <ns> get secret \
  edgion-gateway-admin-credentials -o jsonpath='{.data.token}' | base64 -d)" \
  http://127.0.0.1:12001/configclient/gateway/list
```

**Fail-close behavior:**

| Condition | Response |
|-----------|----------|
| No token configured server-side | `503` on all admin routes (with a startup `WARN`) |
| Missing or wrong token | `401` |
| Correct token | request proceeds |

> **Security caveat:** a non-loopback admin bind (`admin_listen: 0.0.0.0:...`)
> sends a **replayable, non-expiring static token in cleartext** unless fronted by
> mesh mTLS. A `NetworkPolicy` is L3/L4 access control, **not** confidentiality.
> Require mesh mTLS for any non-loopback exposure. The token has no `exp` — on any
> suspected exposure, rotate the Secret and restart the pod immediately:
>
> ```bash
> kubectl -n <ns> delete secret edgion-gateway-admin-credentials
> # re-run deploy.sh (or recreate the Secret), then:
> kubectl -n <ns> rollout restart deployment/edgion-gateway
> ```

### conf_sync_security

**Required.** The conf_sync gRPC channel delivers resolved Secrets (TLS private keys, backend
credentials) to the Gateway, so its transport must be chosen explicitly.

**Omitting the `conf_sync_security` section entirely makes the Gateway refuse to start**
(non-zero exit, with an actionable error). Configure exactly one of:

| Configuration | Result |
|---------------|--------|
| `auto_ca: true` **plus** selected `certs` paths | mTLS — the Controller's internal CA provisions the client cert (recommended on Kubernetes) |
| `auto_ca: true` **alone**, no cert paths | **Refuses to start** — `auto_ca` implies mTLS, so the Gateway needs the paths to the provisioned cert files |
| Selected `certs` entry with `cert` + `key` + `ca` | File-mode mTLS |
| `skip_tls: true` | Plaintext, explicitly opted in (logs ERROR; local dev / non-production only) |
| *(section omitted)* | **Refuses to start** |

> **`auto_ca` is asymmetric — do not copy the Controller's block.** The **Controller** needs
> only `auto_ca: true`: it mints its own server identity in memory. The **Gateway** needs
> `auto_ca: true` **and** the selected `certs` paths, because its client cert arrives as a
> Controller-provisioned Secret that must be read from disk. A bare `auto_ca: true` on the
> Gateway exits non-zero with `conf_sync_security.auto_ca=true but no cert paths are
> configured`.

The choice must match the Controller's — a mismatch causes a handshake failure.

> **Migration**: omitting the section used to mean "plaintext gRPC". Deployments that relied on
> that will now fail to start. Pick one:
>
> ```yaml
> # (a) Kubernetes — auto_ca + the provisioned cert paths (matches the shipped ConfigMap)
> conf_sync_security:
>   auto_ca: true
>   active: primary
>   certs:
>     - name: primary
>       cert: /etc/edgion/conf-sync-certs/client.crt
>       key: /etc/edgion/conf-sync-certs/client.key
>       ca: /etc/edgion/conf-sync-certs/ca.crt
>
> # (b) file-mode mTLS
> conf_sync_security:
>   active: primary
>   certs:
>     - { name: primary, cert: certs/grpc/client.crt, key: certs/grpc/client.key, ca: certs/grpc/ca.crt }
>
> # (c) keep plaintext, explicitly (INSECURE)
> conf_sync_security:
>   active: insecure
>   certs:
>     - { name: insecure, skip_tls: true }
> ```

#### conf_sync_security.certs

`certs` is a list of certificate sets. `active` selects an entry by `name`; it may be
omitted when exactly one entry exists. Duplicate names and unmatched selectors are
rejected. Replace any old singular `tls` block with a `certs` entry.

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `name` | `String?` | — | Entry name, used by the `active` selector |
| `cert` | `String` | — | Client certificate path (PEM, relative to work_dir) |
| `key` | `String` | — | Client private key path (PEM) |
| `ca` | `String` | — | CA certificate path used to verify the Controller server certificate |
| `skip_tls` | `Boolean` | `false` | Explicit plaintext opt-in: `true` skips TLS and connects in plaintext (logs ERROR and raises `edgion_system_error_state{reason="skip_tls"}`) |

When mTLS is enabled, the URI scheme of `gateway.server_addrs` is automatically switched to `https://`. Certificates can be generated with `edgion-cli gen-certs --output file --output-dir <dir>`.

### logging

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `log_dir` | `String` | `logs` | System log directory. **Does not affect business log paths** |
| `log_prefix` | `String` | `edgion-gateway` | Log file name prefix |
| `log_level` | `String` | `info` | Log level: `trace`, `debug`, `info`, `warn`, `error`. Supports module-level filtering |
| `json_format` | `Boolean` | `false` | Emit structured JSON logs |
| `console` | `Boolean` | `true` | Also write logs to stdout |
| `buffer_size` | `Integer` | `10000` | Async log buffer size |

The Gateway always caps `pingora_core::protocols::http::v1::client` and
`pingora_proxy::proxy_h1` at `error`, even if `RUST_LOG` or `log_level` requests a more verbose
level. These upstream Pingora modules contain complete HTTP/1 request-header diagnostics and
cannot be enabled below `error`; other targets retain normal module-level filtering.

### server

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `threads` | `Integer` | CPU core count | Pingora worker thread count; `0` means auto-detect |
| `downstream_h2_stream_window_size` | `Integer` | `65535` | HTTP/2 receive window per stream in bytes; `65535`–`16777216` |
| `downstream_h2_connection_window_size` | `Integer` | `65535` | HTTP/2 receive window per connection in bytes; `65535`–`16777216` |
| `downstream_h2_max_concurrent_streams` | `Integer` | `100` | Maximum simultaneous client streams per HTTP/2 connection; `1`–`1024` |
| `max_downstream_connections` | `Integer` | Unlimited | Process-wide cap on concurrently open downstream connections across all HTTP/HTTPS/TCP/TLS listeners (UDP excluded); `≥ 1`. Over-cap connections are closed at accept, before PROXY parsing and the TLS handshake |
| `downstream_tls_offload_threadpools` | `Integer` | Disabled | Dedicated handshake pools per terminating TLS listener; `1`–`4`, requires the paired field |
| `downstream_tls_offload_thread_per_pool` | `Integer` | Disabled | Threads per handshake pool; `1`–`4`, requires the paired field |
| `work_stealing` | `Boolean` | `true` | Enable Tokio work-stealing to improve CPU utilization |
| `readiness_drain_seconds` | `Integer` | `0` | On Unix SIGTERM, return 503 from `/ready` and continue accepting connections for this many seconds before Pingora drains. The shipped Kubernetes ConfigMap sets 10s and the Pod allows 70s for termination. Size these for endpoint propagation, both Pingora timeouts, UDP cleanup and telemetry flush. |
| `grace_period_seconds` | `Integer` | `30` | Seconds to wait for connections to drain during graceful shutdown |
| `graceful_shutdown_timeout_seconds` | `Integer` | `10` | Force-terminate after this many seconds during shutdown |
| `upstream_keepalive_pool_size` | `Integer` | `128` | Upstream keepalive connection pool size |
| `error_log` | `String` | — | Pingora internal error log file path |

> These settings configure one Gateway process at startup and require a restart to change. For
> GatewayClass-scoped HTTP compression and downstream connection request limits, use
> [EdgionGatewayConfig](./edgion-gateway-config.md).

Downstream HTTP/2 tuning applies uniformly to every HTTP listener supporting h2c and
every HTTPS listener negotiating H2. Omission preserves Pingora defaults, including
its 64 KiB decoded request-header limit. For example, to allow 256 KiB per stream
and 1 MiB per connection with up to 100 concurrent streams:

```yaml
server:
  downstream_h2_stream_window_size: 262144
  downstream_h2_connection_window_size: 1048576
  downstream_h2_max_concurrent_streams: 100
```

The effective stream window multiplied by the effective concurrent-stream limit
must not exceed `67108864` bytes (64 MiB). This is a conservative configuration
credit budget per connection, not a hard limit on process memory or total body size.
Invalid individual values or combinations fail before startup services begin. Each
field is optional; omitted fields retain their own defaults. CLI flags
`--downstream-h2-stream-window-size`, `--downstream-h2-connection-window-size`, and
`--downstream-h2-max-concurrent-streams` override the corresponding YAML fields.
Use integer byte counts, not size strings. Changes require a Gateway restart and
apply to connections established by the restarted process; existing connections
are not updated. These settings do not enable HTTP/2 on a listener where it is
disabled, do not change upstream connection windows, and leave HTTP/1 unchanged.
Larger receive windows may help uploads or client-to-server gRPC messages over
high-latency links. Measure resource use and throughput for your traffic before
increasing them; they do not directly enlarge the client's download receive window.

`max_downstream_connections` bounds the whole process, independent of any
Gateway or route configuration. It bounds downstream TCP-family sockets, the
largest consumer of the file descriptors shared with upstream connections,
config sync, and logging; one HTTP/2 socket can still drive up to
`downstream_h2_max_concurrent_streams` upstream connections. UDP
listeners are not covered (each new UDP source also binds an upstream socket).
Size it below the process `NOFILE` limit with room for upstream sockets (roughly
half of it is a common starting point).

A socket is counted from accept until it closes, including while it is still in
listener admission (for example waiting on a Redis-backed stream plugin), during
the TLS handshake (up to 60 s), and while idle on a keep-alive or TCP relay.
`edgion_downstream_connections_active` reports sockets that completed listener
admission, so it can read slightly below the cap while
`edgion_downstream_connections_rejected_total{reason="global"}` is increasing.
Over-cap connections are closed without a response.

The cap is shared by every listener: one client that holds many idle sockets on
one listener can push all other listeners to the cap. Pair it with a
per-listener [`ConnectionLimit`](../../user-guide/tcp-route/stream-plugins.md#connectionlimit-concurrent-connection-cap)
below the process cap to isolate listeners, and with handshake and idle
timeouts. Admin, probe and metrics ports are not counted, so they stay
reachable at the cap. CLI `--max-downstream-connections` overrides the YAML
field; `0` is rejected.

The cap applies to each Gateway process (each pod), not to the cluster. During
a rolling restart, old and new pods each admit up to the cap.

TLS handshake offload applies to HTTPS and TLS termination listeners. Each distinct
terminating listener owns its own pool: `listeners × pools × threads per pool` must
not exceed 64. Invalid or partial settings fail startup. The threads start on the
first handshake, so startup validation does not guarantee that thread creation will
succeed later. Offload does not cap concurrent handshakes or reserve CPU for
established traffic. Use connection admission separately when needed. Compare
off/on under the same CPU limit for your traffic before enabling it; additional
threads can hurt small or mostly reused-connection deployments. Disable both
fields and restart the Gateway to roll back. The equivalent CLI flags are
`--downstream-tls-offload-threadpools` and
`--downstream-tls-offload-thread-per-pool`; a provided flag overrides its YAML
field.

### Business Logs

All business log types (`access_log`, `ssl_log`, `tcp_log`, `tls_log`, `udp_log`) share the same schema:

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `enabled` | `Boolean` | — | Whether to enable this log type |
| `output.localFile.path` | `String` | — | Log file path (relative to work_dir); independent of `logging.log_dir` |
| `output.localFile.queueSize` | `Integer` | CPU cores × 10000 | Write queue size |
| `output.localFile.rotation.strategy` | `Enum` | — | Rotation strategy (see table below) |
| `output.localFile.rotation.maxFiles` | `Integer` | `10` | Number of rotated files to retain; `0` means unlimited |
| `output.localFile.rotation.checkIntervalSecs` | `Integer` | `30` | Check interval in seconds for the time-based strategies (`daily` / `hourly`). The `Size` strategy is checked after every write batch and is not affected by this field. |

**`rotation.strategy` values:**

| Value | Description |
|-------|-------------|
| `"daily"` | Rotate at midnight each day |
| `"hourly"` | Rotate every hour |
| `"never"` | No rotation |
| `{ size: 104857600 }` | Rotate by file size (bytes), default 100 MB |

The active file keeps its configured name. For an extensionless path such as
`logs/fallback`, archives use `.log`. Both `logs/fallback` and `logs/fallback.log`
produce names such as `fallback.1.log`, `fallback.2026-12-18.log` and
`fallback.2026-12-18-15.log`. Use separate directories or distinct stems for
these writers. Reserve all three archive name formats for the writer, even
after changing strategies. A finite `maxFiles` keeps the most recently modified
archives across these formats. When modification times tie, the new archive
comes first, followed by numbered archives in descending numeric order and
then calendar archives in descending date and hour order.
An unrelated file with an exact archive name can be deleted.
When index `4294967295` is occupied, size rotation reuses the lowest free
positive index. If all indices are occupied, writes continue in the active
file until an index becomes available.

### request_mirror

Configure this top-level block in the Gateway process YAML:

```yaml
request_mirror:
  max_concurrent: 1024
  max_buffered_bytes: 64MiB
```

`max_concurrent` limits total active mirror tasks (`1`–`65536`).
`max_buffered_bytes` limits retained mirror request-body data (`1` byte–`1GiB`).
These are the defaults; both values are configurable and require a Gateway restart.
All routes and plugin instances share one budget, including old and new plugin
generations during hot reload. Exhaustion skips or cancels the mirror copy while
the main request continues. Invalid values and unknown keys fail startup; zero
does not disable either limit. These fields have no CLI or environment override.

The byte budget is not a total process RSS limit: request headers, TLS and
connection overhead are separate. Per-mirror limits remain configurable through
[HTTPRoute mirror annotations](../../user-guide/http-route/filters/gateway-api/request-mirror.md)
or EdgionPlugins inline configuration; standard Gateway API fields are unchanged.

### rate_limit

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `default_estimator_slots_k` | `Integer` | `64` | CMS default slot count (× 1K); memory ≈ `slots_k × 64 KB` |
| `max_estimator_slots_k` | `Integer` | `1024` | Maximum CMS slot count cap |
| `gateway_instance_count` | `Integer` | `1` | Gateway instance count used as divisor for cluster rate limiting. **Must be set correctly for multi-instance deployments** |

### access_log_sensitive

TLS proxy logs (global and per listener) mask backend `upstream_info.addr` and
the destination address inside connection errors and retries. The separate
backend port and surrounding error diagnostics remain readable. TLS proxy and
SSL handshake `sni` remain plain in every mode; the HTTP access-log SNI masking
described below is unchanged. Other TLS/SSL error text is not masked as a whole.
`wrap` marks address fragments while retaining their original values.

Controls redaction of fields marked sensitive in the access log, ssl.log, and plugin log. **`mode=replace` by default** — sensitive values render `***` out of the box. This is a wider blast radius than the built-in field list alone: the nine built-in fields (`direct_peer_ip` / `remote_ip` / `path` / `x_forwarded_for` / `sni` / `request_uri` / client-cert `subject`/`sans`/`cn`), 46 `sensitive()`-marked plugin-log parameters across 13 plugins, DSL `log_warn`/`log_error` user args, ssl.log mTLS-failure cert fields, and — new — any `ext` field declared via [`AccessLogExtern`](../observability/access-log.md) that is not whitelisted in `EdgionGatewayConfig.spec.accessLogExtern.unmaskedKeys`.

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `mode` | `Enum` | `replace` | Redaction mode: `off`, `replace`, or `wrap` |
| `replace_with` | `String` | `"***"` | Replacement string used when `mode=replace` |
| `wrap_prefix` | `String` | `"<E>"` | Prefix added when `mode=wrap` |
| `wrap_suffix` | `String` | `"</E>"` | Suffix added when `mode=wrap` |

### Forwarded request headers

By default, after route matching and before ordinary request plugins, the Gateway replaces
all incoming values of three headers. No configuration is required.

| Header | Default value |
|---|---|
| `X-Forwarded-Proto` | `https` for a downstream TLS connection, otherwise `http` |
| `X-Forwarded-Host` | Original request authority, including IPv6 brackets and any explicit port, before Host rewrites |
| `X-Forwarded-Port` | Valid explicit authority port, otherwise the Gateway listener port |

For example, an HTTP request with `Host: shop.example:8081` yields `http`,
`shop.example:8081` and `8081`, even if a load balancer terminated public TLS.
RealIp trust does not preserve incoming values of these three headers.
Use HTTPRoute `RequestHeaderModifier.set` for a known public origin or
`remove` to omit a header. Retries preserve these edits. The authority still
comes from the request, so restrict allowed hostnames when generating public URLs.
For TLS termination at a trusted proxy, configure
[`spec.forwardedHeaders.trustedIpRefs`](edgion-gateway-config.md#spec-forwardedheaders).
The Gateway always removes incoming `Forwarded` and `X-Forwarded-Prefix` at this stage.
Later explicit request filters may set either header. HTTP/1 hop-by-hop cleanup
can still remove either field named by `Connection`. Global RealIp reads its input
before removal. A route-level RealIp plugin needs a different input header.
The Gateway rejects `Connection: X-Forwarded-Port` to prevent hop-by-hop
processing from removing the port. Ordinary HTTP receives 400. Requests
classified as gRPC at this check receive gRPC status 3.

### Upstream RemoteIp header

`EdgionGatewayConfig.spec.forwardedHeaders.remoteIpHeader` controls the header
that the Gateway writes on upstream HTTP requests after the final request-stage
`RemoteIp` has been resolved. It defaults to `X-Real-IP`, matching the existing
behavior and the common Nginx convention. Operators may choose a custom header,
for example `X-Edgion-Remote-IP`. The configured name is validated and cannot be
a hop-by-hop header, `Host`, `Content-Length`, `X-Forwarded-For`, any of the three
forwarded request headers above, `Forwarded`, `X-Forwarded-Prefix`, or another
reserved transport header. The Gateway overwrites an incoming value with its
canonical value after all request plugins have run.

This output setting is independent from `spec.realIp.realIpHeader`, which names
the downstream header read by the RealIp extractor. The former propagates the
resolved identity upstream; the latter establishes it from a trusted proxy.

Behavior (using `direct_peer_ip=192.168.1.10`):

| Mode | Output |
|------|--------|
| `off` | `192.168.1.10` |
| `replace` | `***` |
| `wrap` | `<E>192.168.1.10</E>` |

**There is no configuration that gives readable `path` + masked `AccessLogExtern` cookie.** `off` makes the whitelist inert (every `ext` field clear); `wrap` writes the raw value into the local log file/stdout (tagged for a downstream ES/ClickHouse pipeline to drop, but present locally). Pick one of the two trade-offs deliberately — this is a design choice, not a gap.

**The repo's own `config/edgion-gateway.yaml` — the file this page documents as the default path — ships `mode: off`, not the `replace` default described above.** That file is the local-dev and integration-harness config; the integration suites assert on `path` and on plugin-log values written through `sensitive(...)`, which need real, unmasked values. A config file with no `access_log_sensitive` section at all gets the `replace` default; running the binary against the repo's shipped file does not, because that file's `access_log_sensitive.mode` is set explicitly. The release image bakes no config (`cicd/docker/Dockerfile.runtime`), so a Kubernetes deployment is unaffected by this file.

## Common Scenarios

### Connecting to a Remote Controller

```yaml
gateway:
  server_addrs: ["http://10.0.0.5:12151"]
```

### Enabling Daily Log Rotation for Access Logs

```yaml
access_log:
  enabled: true
  output:
    localFile:
      path: logs/edgion_access.log
      rotation:
        strategy: daily
        maxFiles: 30
        checkIntervalSecs: 30
```

### Cluster Rate Limiting Configuration

When running multiple Gateway replicas, set `gateway_instance_count` to ensure accurate rate limit accounting:

```yaml
rate_limit_local:
  default_estimator_slots_k: 64
  max_estimator_slots_k: 1024
  gateway_instance_count: 3   # Running 3 Gateway replicas
```

### OIDC Introspection TinyUFO Limits

```yaml
tiny_ufo_ttl_cache:
  default_max_entries: 1024
  default_max_logical_bytes: 4MiB
```

These process defaults apply when OIDC introspection omits its
`tinyUfoTtlCache` override. An override must set `maxEntries` and
`maxLogicalBytes` together. The total logical budget controls TinyUFO record
weights for one cache instance and is not an exact allocator or RSS limit;
enforce the Gateway process hard limit with Kubernetes/cgroup memory limits.
The short-lived OIDC refresh-result cache and the data-plane upstream DNS answer cache (AI
provider endpoints, external jumps and new UDP sessions to `system`-mode
ExternalName Services) use the
independent `lru_cache` defaults; those defaults bound the DNS cache's entry
count across hostname and resolver churn. The DNS cache takes the capacity but
applies its own shard floor, because it is read on every AI attempt and
external-jump request — setting `default_shards` below that floor does not lower
its shard count. LDAP authentication is never cached.
Absolute safety ceilings are 65,536 cache entries, 4,194,304 TinyUFO weight
units (256 MiB of 64-byte logical units). These ceilings are not defaults.

### Redacting Sensitive Fields in Access Logs

`mode: replace` is already the default, so the sensitive built-in fields (client IPs, SNI, client-certificate fields, `AccessLogExtern` `ext` fields not on the whitelist, etc.) are masked out of the box. Only add the block explicitly if you want to override `replace_with`, or opt back into plaintext:

```yaml
access_log_sensitive:
  mode: replace
  replace_with: "***"
```

### Enabling mTLS to Controller

```yaml
gateway:
  server_addrs: ["http://10.0.0.5:12151"]  # scheme is automatically switched to https://

conf_sync_security:
  active: primary
  certs:
    - name: primary
      cert: certs/grpc/client.crt
      key: certs/grpc/client.key
      ca: certs/grpc/ca.crt
```

## Related Documentation

- [Controller Configuration](./controller-config.md)
- [EdgionGatewayConfig CRD](./edgion-gateway-config.md)
- [GeoIP Restriction](../gateway/geoip.md)
- [Access Log Format](../observability/access-log.md)
- [Working Directory Behavior](../../dev-guide/work-directory.md)

## Plugin working memory

`gateway.resource_budget` applies to gRPC JSON transcoding and GraphQL evaluation
across all routes, listeners and configuration generations in one Gateway process.
Changes require a restart. This example adds optional category ceilings to the default total.

```yaml
gateway:
  resource_budget:
    plugin_memory_limit: 512MiB
    limits:
      grpc_json_transcoder: 256MiB
      graphql: 384MiB
```

| Field | Default | Minimum |
|---|---|---|
| `plugin_memory_limit` | `512MiB` | `122MiB` |
| `limits.grpc_json_transcoder` | Total limit | `58MiB` |
| `limits.graphql` | Total limit | `96MiB` |

Each ceiling must fit within the total. Categories compete for shared capacity.
A ceiling does not reserve that amount for its category. Invalid sizes and unknown
fields in this section prevent startup. Size the process for BodyStorage, AI, Wasm,
transport, allocator overhead and other memory separately.

- The total and the transcoder ceiling both include the **same** 26 MiB reserved
  for response conversion. Even at saturation, an admitted RPC can wait for this
  workspace within its remaining deadline. Other conversions can use spare capacity.
- A transcoder request needs 32 MiB to start and retains 6 MiB during upstream
  waits. Outstanding response bytes keep their reservation until the last reference drops.
- GraphQL reserves 96 MiB per synchronous evaluation after any body read. With
  defaults and no other work, five evaluations fit in the remaining 486 MiB.
  The example ceiling of 384 MiB allows four.

New work that cannot reserve capacity returns HTTP 503 without waiting.
These conservative charges model peak working memory. They do not measure process RSS.

## Process-wide request-body storage admission

The startup-only `gateway.request_body_budget` settings apply to all listeners and
GatewayClasses in one process. They are independent of the hot-reloaded
`EdgionGatewayConfig.spec.requestBody` per-request policy.

```yaml
gateway:
  request_body_budget:
    memory_limit: 256MiB
    disk_limit: 2GiB
    max_captures: 1024
    max_files: 1024
```

All values must be positive; invalid sizes and unknown fields abort startup.
Changing these settings requires a restart. Memory limits count storage-owned
payload capacities, including materialized copies and retained replay/snapshot
bytes. Disk limits count reserved spill-file bytes; `max_files` counts open spill
files. `max_captures` counts admitted captures until their last storage, reader or
exported payload owner is released. These are safety defaults, not a total process
heap/RSS or filesystem-space guarantee: transport buffers, plugin parsing/scanner
outputs, metadata, allocator overhead and OS page cache are outside the byte limits.
Retained historical snapshots can add metadata, even within one capture.

A request that cannot reserve capacity fails immediately with HTTP 503 and the
access-log diagnostic `BodyCaptureCapacityExceeded`; there is no capacity wait
queue. Per-request body limits still return 413. Existing storage I/O concurrency
and timeout limits also remain in force. An already detached best-effort request
mirror stops its own copy on capacity exhaustion without changing the main reply.
