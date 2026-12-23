---
name: partial-update-inconsistency-windows
description: Use when reviewing `gateway/runtime/handler.rs::full_set` / `partial_update` "TLS matcher and listener inventory updates are not committed atomically — a concurrent TLS handshake can observe a cross-store epoch mismatch" findings. The cross-store window is an accepted tradeoff. For the intra-store flat/index pair, see `listener-gateway-info-dual-arcswap-merged-snapshot`.
knowledge_type: intentional-design
---

# runtime F-005 — cross-store rebuild ordering in `partial_update` — DESIGN-TRADEOFF

**Status:** ⚠️ accepted tradeoff · 2026-05-28
**Severity:** Low (BadLogic / Concurrency — data-plane hot path observes transient cross-epoch state)
**Scope:** Window 1 (inter-store) only. Window 2 (intra-`ListenerGatewayInfoStore` flat/index) is a separate finding closed by [[listener-gateway-info-dual-arcswap-merged-snapshot]].

## Conclusion

`GatewayHandler::full_set` and `GatewayHandler::partial_update`
(`edgion-gateway/src/runtime/handler.rs`) rebuild two independent ArcSwap-backed
globals **sequentially**, not atomically:

1. `rebuild_gateway_tls_matcher(&gateways)` — single `ArcSwapOption::store` on
   `runtime::matching::tls::GATEWAY_TLS_MATCHER`.
2. `ListenerGatewayInfoStore::prepare` builds the next inventory.
   `GatewayHandler::rebuild_listener_routes` reconciles startup bindings
   and calls `ListenerGatewayInfoStore::publish` under the TCP rebuild lock.
   A single swap publishes flat, indexed and isolated views together (F013).

A handshake can observe new TLS data while the previous listener inventory
is still published. A handshake completed before the change can also precede
a lookup against the new inventory. Either order can cause transient routing
differences. Subsequent lookups after both publications see the updated stores.
This does not rematch an existing connection or impose a bound on affected
requests.

## Core rationale

F005 accepts independent publication of TLS matching and listener routing.
A combined snapshot would couple handshake, routing and store lifetimes and
require changing their readers. The TCP writer now serializes the inventory
swap with route publication to prevent losing a [retained TCP manager](../../listeners/regression-guards/retained-listener-manager-clearing-wire-coverage.md).
It does not cover the preceding TLS swap.

The original assessment assumed back-to-back swaps without contention.
Preparing the inventory and waiting for a concurrent TCPRoute rebuild can
extend this window. The config-sync debounce is not a publication deadline.
No duration bound has been measured. F003 removed the historical
`GatewayConfigStore` from this path. This decision covers only the two
publications above.

## Criteria that would justify revisiting

- Evidence of misrouting, significant TCP writer contention or a requirement
  for coherent TLS and listener publication.
- A planned redesign that already merges the two stores for an unrelated
  reason (e.g. a unified `RuntimeSnapshot` introduced for incremental
  rebuild or for `EdgionGatewayConfig` v1alpha1 hot-reload), at which point
  Window 1 closes "for free".

## Related entries

- [[listener-gateway-info-dual-arcswap-merged-snapshot]] —
  canonical entry for the intra-store flat/index atomic snapshot.
- [[full-set-under-write-lock-intentional]] — sibling
  tradeoff on the conf-sync write-lock side.
- [[partial-update-under-lock-intentional]] — same
  `partial_update` call chain, complementary rationale.
