---
name: route-architecture-consistency
description: Use when reviewing route implementation changes across TCP, UDP, TLS, HTTP, and gRPC; provides the cross-type consistency checklist and architecture comparison matrix.
knowledge_type: intentional-design
---

# Route Architecture Consistency Review

Cross-route consistency checklist and reference for TCP, UDP, TLS, HTTP, and gRPC
route implementations. Use this when reviewing route changes or adding new route
types to ensure architectural alignment.

## Architecture Comparison Matrix

### Data-Plane Structure

| Dimension | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| **Global manager** | `GlobalTcpRouteManagers` | `GlobalUdpRouteManagers` | `GlobalTlsRouteManagers` | `GlobalHttpRouteManagers` | `GlobalGrpcRouteManagers` |
| **Global singleton** | `OnceLock` | `OnceLock` | `OnceLock` | `OnceLock` | `OnceLock` |
| **Legacy alias** | — | — | — | — (removed, gw-http-match-03) | — (removed) |
| **Per-listener manager** | `TcpPortRouteManager` | `UdpPortRouteManager` | `TlsRouteManager` | `HttpPortRouteManager` | `GrpcPortRouteManager` |
| **Route table snapshot** | `TcpRouteTable` | `UdpRouteTable` | `TlsRouteTable` | `DomainRouteRules` | `DomainGrpcRouteRules` |
| **Lock-free read** | `ArcSwap` | `ArcSwap` | `ArcSwap` | `ArcSwap` | `ArcSwap` |

### Index Dimensions

| Dimension | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| **Port** | Yes | Yes | Yes | Yes | Yes |
| **Hostname** | No | No | Yes (SNI via `RadixHostnameMatcher`) | Yes (exact/wildcard/catch-all) | Yes (ordered `RadixHostnameMatcher` + catch-all) |
| **Path** | N/A | N/A | N/A | Yes (radix + regex) | N/A |
| **Service/Method** | N/A | N/A | N/A | N/A | Yes (service+method/service-only/method-only/regex/any) |

### Route Cache & Concurrency

| Dimension | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| **`route_cache`** | `DashMap<String, Arc<TcpRouteUnit>>` | `DashMap<String, Arc<UdpRouteUnit>>` | `DashMap<String, Arc<TlsRouteUnit>>` | `DashMap<String, Arc<HTTPRoute>>` | `DashMap<String, Arc<GRPCRoute>>` |
| **`by_listener`** | `DashMap<ListenerKey, Arc<...>>` | `DashMap<ListenerKey, Arc<...>>` | `DashMap<ListenerKey, Arc<...>>` | `DashMap<ListenerKey, Arc<...>>` | `DashMap<ListenerKey, Arc<...>>` |
| **Extra cache** | — | — | — | — | `route_units_cache: Mutex<HashMap<...>>` |
| **Route table swap** | `ArcSwap<TcpRouteTable>` | `ArcSwap<UdpRouteTable>` | `ArcSwap<TlsRouteTable>` | `ArcSwap<DomainRouteRules>` | `ArcSwap<DomainGrpcRouteRules>` |

### Matching Strategy

| Dimension | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| **Match type** | Oldest eligible route | Oldest eligible route | SNI hostname match | Domain → Path → Deep match | Hostname → ranked Service/Method → Deep match |
| **Match engine** | Preselected optional index | `Vec::first()` | `RadixHostnameMatcher` (exact → wildcard) | `RadixRouteMatchEngine` + `RegexRoutesEngine` | `GrpcMatchEngine` (hostname groups plus five indexed streams merged by build-time rank) |
| **Gateway validation** | Accepted parent and serving listener, then live owner and policy check | Exact accepted attachment, live owner and configuration target for new sessions | No | Yes (`deep_match` with `gateway_infos`) | Yes (`deep_match` with `gateway_infos`) |

### `resolved_listeners` Handling

| Dimension | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| **Has `resolved_listeners`** | Yes | Yes | Yes | Yes | Yes |
| **Fallback when empty** | Skip (warn) | Skip (warn) | Skip (warn) | Skip (warn) | Skip (warn) |
| **Cross-handler rebuild** | Yes (GatewayHandler triggers) | Yes (GatewayHandler triggers) | Yes (GatewayHandler triggers) | Yes (GatewayHandler triggers) | Yes (GatewayHandler triggers) |

### ConfHandler Behavior

| Dimension | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| **`full_set`** | Clear → insert all → `rebuild_all_listener_managers` | Same as TCP | Same as TCP | Clear → insert all → `rebuild_all_listener_managers` | Clear → insert all → `rebuild_all_listener_managers` |
| **`partial_update`** | Compute affected listeners → update cache → `rebuild_affected_listener_managers` | Same as TCP | Same as TCP | Compute affected listeners → update cache → `rebuild_affected_listener_managers` | Same as HTTP |
| **`initialize_route`** | BackendSelector, stream plugins, annotations | BackendSelector | BackendSelector, proxy protocol, upstream TLS, stream plugins, retries | N/A (parsing in `build_domain_route_rules_from_routes`) | N/A (parsing in `parse_route_to_units`) |
| **Post-rebuild publication** | Plugin admission (after rebuild lock release) | Plugin admission (after rebuild lock release) | Plugin admission (after rebuild lock release) | Plugin admission + adaptive AI contributions | Plugin admission |

The TCP/UDP/TLS `conf_handler_impl.rs` full/partial paths release their rebuild
lock before `replace_stream_routes` / `update_stream_routes` publication. Full
replacement includes successfully initialized units only. Partial publication
removes all touched keys and adds their final surviving cached units, preserving
remove/update/add precedence and withdrawing rejected generations. This ordering
does not establish one atomic publication across listener tables and plugin admission.

### Stats

| Dimension | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| **`route_cache`** | Yes | Yes | Yes | Yes (`http_routes`) | Yes (`grpc_routes`) |
| **`listener_count`** | Yes | Yes | Yes | Yes | Yes |
| **Hostname stats** | — | — | — | `exact_domains`, `wildcard_domains`, `has_catch_all` | — |
| **Extra** | — | — | — | — | `resource_keys`, `route_units_cache` |

---

## Proxy Route Loading (Hot Path)

All five protocols match per-listener tables. HTTP/gRPC capture tables with
policy and index in one publication; L4 loads its retained manager snapshot.

| Protocol | Proxy struct | Route load | Match call |
|----------|-------------|------------|------------|
| **TCP** | `EdgionTcpProxy` | `self.tcp_route_manager.load_route_table()` | `route_table.match_route()` → preselected eligible unit |
| **UDP** | `EdgionUdpProxy` | `self.udp_route_manager.load_route_table()` for a new client session | `route_table.match_route()` → first; established sessions use their pinned upstream |
| **TLS** | `EdgionTlsTcpProxy` | `self.tls_route_manager.load_route_table()` | `route_table.match_route(sni)` |
| **HTTP** | `EdgionHttpProxy` | captured publication `http_routes(&self.http_route_manager)` | `port_routes.match_route(session, ctx, &gateway_infos)` |
| **gRPC** | `EdgionHttpProxy` (shared) | captured publication `grpc_routes(&self.grpc_route_manager)` | `try_match_grpc_route(&grpc_routes, session, ctx, &gateway_infos)` |

All proxy instances hold an `Arc` to the per-listener manager selected during
listener construction. HTTP and gRPC share `EdgionHttpProxy`, which retains both
manager handles as immutable identities. Each HTTP/gRPC accessor compares its
captured Weak manager token with the physical handle and exposes the captured
table, or the prebuilt empty table for that family on mismatch. HTTP/gRPC never
reload the manager table during a request. L4 loads the current inner `ArcSwap`
snapshot. No proxy resolves a manager through the global `DashMap` on its hot path.

When a listener registry entry is removed, rebuild clears the old manager before
dropping it from `by_listener`. A proxy that still retains that `Arc` therefore sees
an empty snapshot on later L4 loads. HTTP/gRPC captures after retirement cannot
borrow the new manager's table through the old handle. Already captured HTTP/gRPC
requests may finish with their coherent old tables and scopes. Later recreation
installs a distinct manager, so it cannot revive the retired family through the
old handle; another family that remains referenced retains its own reachability.

Live recovery after Gateway deletion/recreation is outside the
[supported lifecycle](../../listeners/intentional-design/gateway-recreation-requires-restart.md)
and requires a data-plane restart. This limitation does not excuse stale routes
after deletion or breakage of Route-only hot reload under an existing Gateway.

---

## Controller Handler Checklist

Every route handler (`ProcessorHandler<T>`) must implement:

| Method | Required behavior |
|--------|-------------------|
| `validate` | `validate_*_route_if_enabled` + `validate_backend_refs` |
| `parse` | `record_cross_ns_refs`, `register_service_refs`, mark `ref_denied`, resolve `resolved_listeners` (and `resolved_hostnames` for L7) |
| `on_change` | Finalize the Gateway dependency set. Notify dropped parents and Gateways whose accepted listener attachments changed. |
| `on_delete` | Clear dependencies and accepted attachments. Notify Gateways whose listener counts need refreshing. |
| `update_status` | Derive parent conditions and accepted listener attachments from the Route's validation results |

Route handlers subscribe to eligible Gateway parents before reading the
Gateway snapshot and finalize the exact set in `on_change()` after attachment
counts are updated. See the [handler requeue rule](../../handler-requeue/mandatory-design/handler-requeue-rule.md).

### Controller Handler Comparison

| Aspect | TCP | UDP | TLS | HTTP | gRPC |
|--------|-----|-----|-----|------|------|
| `validate()` | `validate_tcp_route_if_enabled` | `validate_udp_route_if_enabled` | `validate_tls_route_if_enabled` | `validate_http_route_if_enabled` | `validate_grpc_route_if_enabled` |
| `validate_backend_refs` | Yes | Yes | Yes | Yes | Yes |
| `record_cross_ns_refs` | Yes | Yes | Yes | Yes | Yes |
| `register_service_refs` | Yes | Yes | Yes | Yes | Yes |
| `ref_denied` marking | Yes | Yes | Yes | Yes | Yes |
| Clear `resolved_listeners` before resolve | Yes | Yes | Yes | Yes | Yes |
| Resolve `resolved_listeners` | Yes | Yes | Yes | Yes | Yes |
| Resolve `resolved_hostnames` | No (L4) | No (L4) | No | Yes | Yes |
| Hostname resolution annotation | No | No | No | Yes | Yes |
| Warn when `resolved_listeners` empty | Yes | Yes | Yes | No | No |
| Finalize Gateway dependencies | Yes | Yes | Yes | Yes | Yes |
| Track accepted listener attachments | Yes | Yes | Yes | Yes | Yes |
| Requeue affected parent Gateways | Yes | Yes | Yes | Yes | Yes |

---

## Access Log Consistency

| Protocol | Log struct | Trigger | Covers failures? |
|----------|-----------|---------|------------------|
| TCP | `TcpLogEntry` | Per connection (on disconnect) | Yes — all status codes |
| UDP | `UdpLogEntry` | Per session (on timeout) + per-packet (on failure) | Yes |
| TLS | `TlsContext` (serialized) | Per connection (on disconnect) | Yes (if `tls_proxy_log_record` enabled) |
| HTTP | `AccessLogEntry` | Per request | Yes |
| gRPC | `AccessLogEntry` | Per request (shared HTTP pipeline) | Yes |

---

## Data-Plane Design Rules

1. **No `tracing::*` in hot path** — match/proxy functions must not call tracing macros
2. **ArcSwap for route tables** — all route types use `ArcSwap` for lock-free concurrent reads
3. **ConfHandler rebuild** — `full_set` always full-rebuild; `partial_update` rebuilds only affected listeners
4. **Stats for leak detection** — every manager exposes `stats()` → `*Stats` struct used by `/api/v1/debug/store-stats`
5. **Per-listener isolation** — all five route types use `Global*RouteManagers` with `by_listener: DashMap<ListenerKey, Arc<*PortRouteManager>>`

---

## Known Differences (Acceptable)

These differences exist by design and do not need unification:

1. **TLS has hostname (SNI) matching within per-listener tables** — combines listener + hostname dimension; TCP/UDP have no hostname dimension
2. **HTTP and gRPC have multi-level hostname matching** — exact → wildcard → catch-all within per-listener tables; gRPC continues through broader groups after full-predicate failures. See [the gRPC regression guard](../regression-guards/grpc-method-matching-and-precedence.md).
3. **HTTP and gRPC share one proxy** — `EdgionHttpProxy` retains separate manager identities and reads tables from its captured coherent publication; the three L4 proxies load their retained family-specific manager snapshots
4. **TLS has dual logging (global + per-listener)** — historical compatibility
5. **gRPC has `route_units_cache` with `Mutex`** — needed because gRPC pre-parses routes into `GrpcRouteRuleUnit` units; HTTP parses inline during route table build
6. **HTTP has adaptive AI contribution publication** in addition to the plugin-admission publication shared with gRPC. Backend traffic and load-balancing policy are independently owned by typed `EdgionBackendTrafficPolicy` through `BackendTrafficPolicyStore`; no route family owns an LB-policy synchronization lifecycle.
7. **~~HTTP/gRPC have 3-tier port fallback~~** — removed; all protocols now skip routes without `resolved_listeners` (skip+warn)

---

## Gateway-driven rebuild (all five route families)

HTTP and gRPC route full_set/partial_update may execute before or after Gateway
full_set (independent gRPC watch streams, non-deterministic order). To handle this:

Gateway full and delta updates prepare one scoped snapshot, validate it and
publish the listener inventory. The change set targets each affected family.
HTTP and gRPC share HTTP(S) keys. A metadata-only change publishes the new
request view without rebuilding their route tables. Stream families use
their own logical keys and preserve their existing bound handles separately
from routing eligibility. Delegation identity refresh remains independent.

This ensures routes cached before Gateways arrived are redistributed to the
correct per-listener managers once `ListenerGatewayInfoStore` is populated. For
TCP, TLS, and UDP, the same dispatch also removes orphan manager entries and clears
snapshots still visible through retained listener handles.

---

## Inconsistencies (Actionable)

| # | Finding | Severity | Affected | Recommendation |
|---|---------|----------|----------|----------------|
| 1 | ~~L4 handlers retained stale listener keys before resolution~~ | ~~Medium~~ | ~~Controller handlers~~ | **Resolved** — `handlers/{tcp_route,udp_route,tls_route}.rs` clear `route.spec.resolved_listeners` before resolving parents. Shared admission can still leave valid attachments to conflicted listeners. |
| 2 | ~~TCP/UDP/TLS warn when `resolved_listeners` is empty after `parse()`; HTTP/gRPC do not~~ | ~~Low~~ | ~~Controller handlers~~ | **Resolved** — all protocols now skip+warn when `resolved_listeners` is empty (Service refactoring) |
| 3 | ~~HTTP/gRPC stored raw route values directly while TCP/UDP/TLS cached raw route `Arc`s~~ | ~~Low~~ | ~~Gateway route managers~~ | **Resolved by architecture evolution** — HTTP/gRPC caches now hold `Arc` schema resources; TCP/UDP/TLS caches hold compiled route units so selectors and plugin state survive listener-table rebuilds |
| 4 | gRPC `route_units_cache` uses `Mutex`; all other caches use `DashMap` | Low | gRPC route manager | Consider `DashMap` if contention becomes measurable |
| 5 | ~~TCP stream-plugin fail-close logged via `tracing::warn!` on the per-connection hot path; TLS used `ctx.err_log`~~ | ~~P1~~ | ~~`routes/tcp/edgion_tcp.rs`~~ | **Resolved** (gateway-routes-01, 2026-05-24) — `check_stream_plugins` now returns `StreamPluginCheck::Deny(&'static str)`; reason flows into `TcpContext.deny_reason` → `TcpLogEntry`, matching the TLS access-log channel. See [../observability/tcp-stream-plugin-no-tracing.md](../../observability/mandatory-design/tcp-stream-plugin-no-tracing.md) |
| 6 | ~~gRPC `GrpcMatchEngine::match_route` propagated `deep_match` `Err` via `?` at every priority tier, aborting the whole match and masking lower-priority buckets; HTTP's `try_route_deep_match` deliberately swallows the `Err` and continues~~ | ~~P3~~ | ~~`routes/grpc/match_engine.rs`~~ | **Resolved** (gateway-routes-06, 2026-05-24) — added private `try_route_deep_match_unit` helper (`Ok(None) \| Err(_) => None`); all 7 tier call sites now use it instead of `?`, mirroring `routes/http/match_engine/radix_route_match.rs::try_route_deep_match`. Only `parse_grpc_path` still propagates `Err`. Latent only (today `deep_match` never returns `Err` because `match_header` always returns `Ok`) |
| 7 | Historical mixed-case wildcard finding (`gateway-routes-03`): the recorded store-lowercasing and case-insensitive suffix fix does not describe the current implementation | Not established for canonical inputs | `runtime/matching/route.rs`, `runtime/store/listener_gateway_info.rs` | **Current scope:** PGIS preserves listener hostname bytes; wildcard matching uses case-sensitive `ends_with`, while exact matching uses `eq_ignore_ascii_case`. Canonical Gateway hostname grammar is lowercase, and HTTP host / ClientHello SNI input paths normalize case. This is not a general matcher normalization guarantee: configured `fallback_sni` is returned verbatim. The historical mixed-case configuration example does not establish a defect for canonical inputs; re-evaluate if an accepted input path violates these assumptions, without treating the old resolution claim as current evidence. |
| 8 | ~~Random iteration could decide TCP/UDP selection on an over-bound listener~~ | ~~P3~~ | ~~`routes/tcp/tcp_route_table.rs`, `routes/udp/udp_route_table.rs`~~ | **Resolved** (gateway-routes-05, 2026-05-25) by deterministic minimum-key selection. Both now rank creation time before the key. TCP ranks only [eligible owners](../regression-guards/tcp-connection-snapshot-ownership.md). |

---

## Improvement Backlog

The `gateway-routes-06` helper/tier description above is historical. The current
ranked gRPC `select` loop uses `deep_match(...).ok().flatten()` and preserves the
same error-continuation contract; the seven-tier helper no longer exists.

| # | Item | Priority | Status |
|---|------|----------|--------|
| 1 | ~~Per-listener isolation for HTTP/gRPC~~ | ~~P3~~ | **Done** — implemented per-listener `GlobalHttpRouteManagers` / `GlobalGrpcRouteManagers` with `ListenerKey` |
| 2 | ~~Align `resolved_listeners` clearing in TCP/UDP/TLS controller handlers~~ | ~~P4~~ | **Done** — see inconsistency 1 |
| 3 | ~~Align warning behavior for empty `resolved_listeners` across all handlers~~ | ~~P4~~ | **Done** — unified skip+warn behavior across all protocols |
| 4 | Consider `DashMap` for gRPC `route_units_cache` | P5 | Open |

---

## File Reference

| Component | TCP | UDP | TLS | HTTP | gRPC |
|-----------|-----|-----|-----|------|------|
| Global manager | `routes/tcp/routes_mgr.rs` | `routes/udp/routes_mgr.rs` | `routes/tls/routes_mgr.rs` | `routes/http/routes_mgr.rs` | `routes/grpc/routes_mgr.rs` |
| Per-port manager | (same file) | (same file) | (same file) | (same file) | (same file) |
| Route table | `routes/tcp/tcp_route_table.rs` | `routes/udp/udp_route_table.rs` | `routes/tls/gateway_tls_routes.rs` | `routes/http/routes_mgr.rs` | `routes/grpc/routes_mgr.rs` |
| ConfHandler | `routes/tcp/conf_handler_impl.rs` | `routes/udp/conf_handler_impl.rs` | `routes/tls/conf_handler_impl.rs` | `routes/http/conf_handler_impl.rs` | `routes/grpc/conf_handler_impl.rs` |
| Proxy | `routes/tcp/edgion_tcp.rs` | `routes/udp/edgion_udp.rs` | `routes/tls/proxy.rs` | `routes/http/proxy_http/` | `routes/grpc/integration.rs` |
| Controller handler | `handlers/tcp_route.rs` | `handlers/udp_route.rs` | `handlers/tls_route.rs` | `handlers/http_route.rs` | `handlers/grpc_route.rs` |
| Access log | `observe/logs/tcp_log.rs` | `observe/logs/udp_log.rs` | `observe/logs/tls_log.rs` | `observe/access_log/entry.rs` | (shared with HTTP) |
| Runtime handler | `runtime/handler.rs` (cross-handler rebuild) | (same) | (same) | (same) | (same) |

## TCP/UDP first-match preparation

The TCP/UDP table builders retain every compiled unit Arc and its contribution
to `route_count` and manager residue statistics. Matching exposes at most one
unit. UDP swaps the first minimum into position zero. TCP records an optional
index after matching accepted parents against serving listeners. This keeps
the connection lookup constant-time at the cost of rebuilding TCP tables when
logical ownership changes. Neither protocol needs a full sort. Both compare `metadata.creationTimestamp` first (missing timestamps sort
first), then the canonical `namespace/name` string derived from each unit.
They preserve first-equal identity and skip key generation for empty and
singleton tables. Removing the winner promotes the next eligible route.

This reduces cold construction comparisons/key generation to linear work; it
makes no measured request-throughput or retained-memory claim. Re-evaluate if
matching gains candidate iteration, table ordering becomes externally visible,
or unit destruction acquires order-dependent effects. Mirrored table tests
cover canonical serialized-key ordering, equal-key Arc identity, empty input,
and retention/release of every unit after the source map is dropped.

## HTTP/gRPC listener-key ownership during rebuild

Full and affected rebuilds first use the eligible-only key set for route
filtering. After the final eligibility check, that set moves into the manager
retention set and consumes the declared keys. This preserves the distinction
between eligible routing and declared-but-rejected empty-handle retention.
Do not extend with declarations before filtering. Pre-creation, publication,
stale clearing and orphan handling keep their original order.

The owned input keys move into these sets rather than being copied into two
independent tables. Only membership is observed; hash iteration does not choose
routes. This reduces cold key copying and set construction without a measured
throughput claim. Re-evaluate if a later consumer still needs the eligible-only
set or declarations, or iteration becomes observable. Existing manager tests
cover retained handles and clearing; the early-union exclusion is additionally
established by source review, not a cached-route rejection test claim.
