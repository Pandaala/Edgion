---
name: controller-requeue
description: Cross-resource requeue mechanism — runtime-owned dispatch, dependency managers/indexes, post-init revalidation, intentional cycles, and TriggerChain safety.
---

# Cross-resource Requeue Mechanism

## Overview

The Controller uses a requeue-based reconciliation pattern to handle dependencies between resources. When resource A changes, resource B that depends on A is re-enqueued (re-processed) to pick up the latest state. This loosely coupled design supports any resource arrival order — it works correctly during both the init phase and runtime.

Core components:

- **Workqueue** (one per resource type) — ready queue + delay heap, supports dedup (dirty requeue pattern)
- **ControllerRuntime.processor_registry** — per-ConfCenter processor ownership and cross-resource dispatch
- **TriggerChain** — causality trace chain that records the requeue cascade path to prevent infinite loops

## Core Trigger Categories

The categories below are navigation aids, not an exhaustive fixed count. Handler
hooks also cover route delegation, policy-sibling precedence,
ConfigMap, plugin/config-data references, and other runtime-owned indexes.

### 1. GatewayRouteIndex

**Purpose**: resolve Route ↔ Gateway dependencies (hostname, port, sectionName)

| Direction | Trigger | Target resources | Mechanism |
|---|---|---|---|
| Gateway → Routes | Published listener attachment inputs changed, or Gateway was unpublished | Registered Route kinds | `after_publish` atomically compares associated listener records and collects dependents; `after_unpublish` clears the record and requeues dependents |
| Gateway → EdgionTls / EdgionAcme | Listener inputs change or Gateway is withdrawn | Registered TLS and ACME resources | Recompute attachments against the published Gateway |
| Kubernetes Namespace → selector consumers | Changed Namespace labels or a subsequent LIST | Published selector Gateways, their indexed HTTPRoute, GRPCRoute, TCPRoute, UDPRoute, TLSRoute and EdgionTls dependents | Wake even denied consumers directly because listener comparison excludes observed Namespace labels. EdgionAcme does not use this selector. |
| Route → Gateway | Accepted listener attachments change, or a Gateway parent is dropped | Affected Gateways | Refresh listener counts and clean up former parents after replacing the route's dependencies |
| Post-init | `trigger_gateway_route_revalidation()` | All routes registered in the index | One-shot run that covers the case where Gateway arrives before Route |

**Registration rule**: a Handler that resolves Gateway dependencies must maintain the GatewayRouteIndex on apply and remove its edges on delete. Ordinary Route handlers finalize their edges in `on_change`; EdgionTls installs its exact edges in `parse` before reading the published Gateway.

HTTPRoute, GRPCRoute, TCPRoute, UDPRoute and TLSRoute register new parent edges before reading Gateway
snapshots. Their normal `on_change` still replaces the complete edge set and
requeues dropped parents after attachment counts change. Use `RouteAttachment::subscribe`,
`finish` and `remove` in the Route handlers for these transitions. Keep the
handler's eligibility checks before subscription. EdgionTls and EdgionAcme
install their own exact parent sets before their first Gateway read.

**Key files**:
- `gateway_route_index.rs` — forward/reverse index + associated listener routing-input records
- `handlers/gateway.rs` — after_publish/after_unpublish: update comparison records and requeue routes after cache publication/removal
- `handlers/{http_route,grpc_route,tcp_route,udp_route,tls_route}.rs` — register eligible parents in parse, then finalize index edges in on_change
- `handlers/edgion_tls.rs` — parse: register before reading the published Gateway; on_change has no index work

### 2. SecretRefManager

**Purpose**: resolve Secret dependencies (TLS certificates, authentication credentials)

| Direction | Trigger | Target resources | Mechanism |
|---|---|---|---|
| Secret → dependents | Secret create/update/delete | Gateway, EdgionTls, EdgionPlugins, EdgionAcme | `trigger_cascading_requeue()` — query the forward index for all resources referencing this Secret and requeue each one |
| Post-init | `trigger_gateway_secret_revalidation()` | All Gateways | One-shot run that covers the case where Secret arrives later than Gateway |

**Key files**:
- `ref_manager.rs` — generic `BidirectionalRefManager<ResourceRef>`
- `handlers/secret.rs` — on_change/on_delete: cascading requeue
- `secret_utils/secret_ref.rs` — SecretRefManager type alias

### 3. ServiceRefManager

For ctrl-proc-05, keep mirror key encoding private. Use `forwarding_routes` for ancestors and `policies` for declared policy subscribers, including unresolved ones. Only Service events use the union. Route replacement keeps unchanged forwarding edges visible while retiring previous mirrors. Register current mirrors before authorization. No second index or queue is needed.

**Purpose**: resolve Service backend dependencies, covering all route types

| Direction | Trigger | Target resources | Mechanism |
|---|---|---|---|
| Service → dependents | Service publication or withdrawal | Routes, mirror-enabled EdgionPlugins and backend policies registered for the Service | `ServiceRefManager::event_refs` collects owners using forwarding and mirror keys and deduplicates them |
| BackendTLSPolicy → EdgionBackendTrafficPolicy | A published Service gains, loses or changes a TLS validation hostname | Declared Service subscribers whose authority pattern rejects the old or new hostname | Compare the old and new TLS policy after publication or withdrawal. Include rejected traffic policies and enqueue each affected owner once. |
| Route → backend policies | Forwarding targets or parent Gateway keys changed | BackendTLSPolicy and EdgionBackendTrafficPolicy on affected Service or EdgionBackend targets | With the same nonempty parents, notify targets added or removed. With different parents, notify targets on either side. Two empty parent sets, mirror references and listener sections contribute no change in ancestry. |

**Key files**:
- `service_ref.rs` — ServiceRefManager (role-specific wrapper around `BidirectionalRefManager<ResourceRef>`)
- `handlers/service.rs` — requeue dependents after the Service enters or leaves the published cache
- `handlers/route_utils.rs` — `register_route_backend_refs()` updates forwarding edges during Route parsing

### 4. CrossNamespaceRefManager

**Purpose**: when a ReferenceGrant changes, revalidate all affected cross-namespace references

| Direction | Trigger | Target resources | Mechanism |
|---|---|---|---|
| ReferenceGrant → referencing resources | ReferenceGrant create/update/delete | Routes and resources holding cross-namespace references | `CrossNsRevalidationListener` listens for change events and requeues affected resources |
| Post-init | `trigger_full_cross_ns_revalidation()` | All resources that registered cross-namespace references | One-shot run that handles ReferenceGrant arrival-order issues |

**Key files**:
- `ref_grant/cross_ns_ref_manager.rs` — namespace-level reference management
- `ref_grant/revalidation_listener.rs` — listener + post-init revalidation functions

### 5. AttachedRouteTracker

**Purpose**: track which Routes are attached to which Gateways, used to update the `attachedRoutes` count in Gateway status

| Direction | Trigger | Target resources | Mechanism |
|---|---|---|---|
| Route → Gateway | An accepted listener attachment is added or removed | Gateways owning the affected listeners | Compare the route's old and new sets of (Gateway key, listener name) pairs. A move between listeners on the same Gateway refreshes that Gateway once. |

**Key files**:
- `attached_route_tracker.rs` — attachment-state storage
- `handlers/mod.rs` — Gateway dependency replacement and removal
- `context.rs` — combine attachment changes with dropped parents and enqueue each affected Gateway once

### 6. EdgionGatewayConfig → GatewayClass (params revalidation)

**Purpose**: keep the GatewayClass `ResolvedRefs` / `Accepted` conditions in sync with whether the `EdgionGatewayConfig` named by `parametersRef` exists (controller-07) and with this deployment's view of that EGC's references (ctrl-proc2-02). Secret/ConfigMap and EdgionPlugins changes requeue the registered EGC. A change in the availability diagnostic for a global trusted IpList directly requeues only currently referencing owned classes.

| Direction | Trigger | Target resources | Mechanism |
|---|---|---|---|
| EdgionGatewayConfig → GatewayClass | EGC create/update/delete, or any EGC reprocess (incl. dependency-driven requeues) | Owned raw GatewayClasses that select this EGC | Requeue each matching class after publication or withdrawal so it re-resolves `parametersRef` |
| EdgionGatewayConfig → Gateway | First EGC publication or withdrawal | Raw Gateways whose published class selects this EGC | Re-evaluate shared listener admission, which requires the selected EGC to be published |
| Post-init | `trigger_gatewayclass_params_revalidation()` | All GatewayClasses | One-shot run covering the case where a GatewayClass is processed before its EGC during init |

**Key files**:
- `handlers/edgion_gateway_config.rs` — post-publication notifications in `notify_config_classes()`
- `handlers/gateway_class.rs` — `update_status()` resolves `parametersRef` existence via the processor registry
- `ref_grant/revalidation_listener.rs` — `trigger_gatewayclass_params_revalidation()`

Class notification uses the raw selection to include classes still being published or retargeted. The Gateway worker reads published objects when admitting a shared listener, so the existence notification follows the EGC cache mutation.

## Post-Init Revalidation (CachesReady)

After all processors are cache-ready, `run_post_cache_ready_revalidations()` runs the authoritative sequence:

| # | Function | Effect |
|---|---|---|
| 1 | `trigger_full_cross_ns_revalidation()` | Requeue all resources with cross-namespace references |
| 2 | `trigger_gateway_secret_revalidation()` | Requeue all Gateways |
| 3 | `trigger_gateway_route_revalidation()` | Requeue all routes registered in gateway_route_index |
| 4 | `trigger_gatewayclass_params_revalidation()` | Requeue all GatewayClasses to re-resolve `parametersRef` |
| 5 | `trigger_delegation_parent_revalidation()` | Requeue every delegating parent HTTPRoute so edges, keys and levels settle after init |
| 6 | `trigger_grpc_delegation_parent_revalidation()` | Same for delegating parent GRPCRoutes |

Call sites:
- `kubernetes/center.rs` (main initialization + HA all-serve reload)
- shared non-Kubernetes lifecycle (FileSystem and Etcd)

## Handler on_change/on_delete Inventory

| Handler | on_change | on_delete | Registered managers |
|---|---|---|---|
| HTTPRoute | yes | yes | gateway_route_index, attached_route_tracker, cross_ns_ref, service_ref |
| GRPCRoute | yes | yes | gateway_route_index, attached_route_tracker, cross_ns_ref, service_ref |
| TLSRoute | yes | yes | gateway_route_index, attached_route_tracker, service_ref |
| EdgionTls | no index work; registered in parse | yes | gateway_route_index, secret_ref |
| TCPRoute | yes | yes | gateway_route_index, attached_route_tracker, cross_ns_ref, service_ref |
| UDPRoute | yes | yes | gateway_route_index, attached_route_tracker, cross_ns_ref, service_ref |
| Gateway | after_publish | after_unpublish + on_delete | gateway_route_index (consumer) |
| Secret | yes | yes | triggers cascading requeue |
| Service | after_publish | after_unpublish | requeues Service reference consumers |
| ReferenceGrant | yes | yes | CrossNsRevalidationListener |
| ConfigMap | yes | yes | requeues resources that depend on referenced ConfigMap data |
| EndpointSlice | no | no | conf_sync relays the slice to Gateway backend discovery |
| GatewayClass | after_publish | after_unpublish | requeues matching raw Gateways on publication, withdrawal, incarnation or parameter-selection changes |
| EdgionGatewayConfig | yes | yes | requeues selecting owned raw classes and wakes Gateways using the published class selection when EGC existence changes (path 6) |

> Kubernetes Gateway eligibility reads raw class ownership and the matching published class UID. Shared listener admission also reads the published class selection and EGC existence. Class status alone affects neither input. Listener reconstruction and data-plane policy updates follow the lifecycle of their own conf_sync resource. See `skills/04-review/handler-requeue/intentional-design/controller-06-gatewayclass-egc-no-gateway-requeue.md`.

## Cycle Safety

### TriggerChain

The worker extends the incoming `TriggerChain` with its own kind and key before
invoking a handler. `ctx.requeue(kind, key)` logs an error and drops the next
notification when the current depth reaches `max_trigger_depth` (default 20)
or the target pair already occurs `max_trigger_cycles` times (default 5).
The limits apply to one cascade. A later independent event can start a new one.

Each key can have both a ready entry and one outstanding timer. Repeated delayed
requests leave the first timer and its chain in place. When that timer fires
against a ready entry, the deeper chain survives. Ties retain the ready chain.
Dequeuing clears ready membership before processing, allowing a new notification
while the worker is busy. Check both stages when testing for convergence.

### Common Cycles and Change Guards

Route ↔ Gateway is one important bidirectional relationship:

- **Gateway after_publish → requeue Routes**: triggered only when associated Listener routing inputs change. Records include logical name, optional hostname, physical key, raw port/protocol, allowedRoutes and the listener eligibility used by HTTP-01. Unpublish clears the record and requeues dependents.
- **Route → Gateway**: requeue Gateways whose accepted listener attachments changed, plus dropped Gateway parents on dependency replacement. Reprocessing a Route with the same parents and accepted attachments leaves the Gateway queue untouched.

Route delegation can also requeue parents and children of the same kind (target
children, declared parents, and level dependents, at most four hops; a cycle
terminates because levels above five become "none"), and
policy sibling-precedence changes can requeue peers. Change-detection guards
reduce churn. TriggerChain bounds cascades that preserve the chain through dispatch.

Do not model the full requeue graph as a DAG. Before adding an edge, identify its
reverse or sibling paths, ensure stable no-change behavior, and preserve the
TriggerChain through delayed-queue dedup/merge.
