---
name: add-new-resource-guide
description: Workflow for adding a new resource type to Edgion. Use when introducing a new Gateway API, Edgion, or Kubernetes resource and wiring it through the resource type, ResourceKind/defs, controller handlers, config sync, gateway handlers, admin APIs, CRDs, and tests.
---

# Add New Resource

Use this guide when a task adds a brand new resource kind, not when you are only extending an existing spec.

## Start With The Right Mental Model

Current Edgion architecture is:

- Controller side: `ResourceProcessor<T>` owns `ServerCache<T>`
- `ConfigSyncServer` serves watch/list for the complete ready set published from `ControllerRuntime.processor_registry`
- Gateway side: `ConfigClient` owns per-kind `ClientCache<T>` and optional `ConfHandler<T>`

Do **not** follow the old pattern of manually adding controller-side `ConfigServer` fields. That is outdated in this repository.

## First Classify The Resource

Before editing files, decide these five things:

1. Is it namespaced or cluster-scoped?
2. Is it a Gateway API resource, an Edgion CRD, or a native K8s resource?
3. Should it sync to Gateway, or remain controller-only?
4. Does it need a controller `ProcessorHandler`, a gateway `ConfHandler`, or both?
5. Does it depend on other resources such as Gateway, Service, Secret, or ReferenceGrant?

These answers determine almost every file you need to touch.

## Recommended Working Pattern

Pick the closest existing resource and trace it end to end before editing.

Useful templates:

- Route-like resources: `HTTPRoute`, `GRPCRoute`, `TLSRoute`
- TLS / Secret dependent resources: `EdgionTls`, `EdgionAcme`
- Plugin-like resources: `EdgionPlugins`, `EdgionStreamPlugins`, `EdgionConfigData`
- Controller-only / no-sync resources: `ReferenceGrant`, `Secret`
- Cluster-scoped base config resources: `GatewayClass`, `EdgionGatewayConfig`

Pattern references:

- For a route-like resource that syncs to Gateway and becomes runtime route state, see [add-resource-route-like.md](add-resource-route-like.md)
- For a controller-only resource that drives validation/requeue but should not sync to Gateway, see [add-resource-controller-only.md](add-resource-controller-only.md)
- For a plugin-like resource that resolves secrets and becomes reusable runtime config, see [add-resource-plugin-like.md](add-resource-plugin-like.md)
- For a cluster-scoped base-conf resource, see [add-resource-cluster-scoped.md](add-resource-cluster-scoped.md)

Useful search pattern:

```bash
rg -n "EdgionAcme|ResourceKind::EdgionAcme|edgion_acme" edgion-{resources,controller,gateway,common,tests} config/crd
```

Replace `EdgionAcme` with the closest analog for your new resource.

## Core Checklist

### 1. Define The Resource Type

Always update:

- `edgion-resources/src/resources/<resource>.rs` or `edgion-resources/src/resources/<resource>/mod.rs`
- `edgion-resources/src/resources/mod.rs`
- `edgion-resources/src/lib.rs` only if you introduce a new export pattern beyond the normal `resources::*` flow

Notes:

- Keep `kind`, `group`, `version`, scope, and status type aligned with the actual API contract.
- Operator-facing serialized fields must be declared in the CRD schema.
- Controller-resolved fields needed by the Gateway must remain serde-serialized and use `#[schemars(skip)]`; do **not** use `#[serde(skip)]` for them.
- Resolved Secret values additionally use the appropriate redaction adapter.
- Use `#[serde(skip)]` only for pure in-process caches that the receiving process re-derives.

### 2. Register It In The Resource System

Always update:

- `edgion-resources/src/resource/kind.rs`
- `edgion-resources/src/resource/defs.rs`
- `edgion-resources/src/resource/meta/impls.rs`

Notes:

- `kind.rs` is still manual in this repo. Add the enum variant, `as_str()`, and `from_kind_name()` support.
- `defs.rs` is the single source of truth for cache field names, capacities, aliases, and registry behavior.
- `meta/impls.rs` is where `impl_resource_meta!` lives, including any `pre_parse` hook.
- If the resource should stay controller-only by default, consider whether `DEFAULT_NO_SYNC_KINDS` in `edgion-resources/src/resource/defs.rs` should include it.

### 3. Wire The Controller Side

Usually update:

- `edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/<resource>.rs`
- `edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/mod.rs`
- `edgion-controller/src/conf_mgr/conf_center/non_kube_common.rs` (`spawn_all_controllers`, shared by FileSystem and Etcd)
- `edgion-controller/src/conf_mgr/conf_center/kubernetes/controller.rs`

What the handler usually owns:

- validation
- parse / derived runtime fields
- status updates
- dependency registration and requeue behavior

Important rules:

- Subscribe in `gateway_route_index` before the first Gateway snapshot read. For Routes, use `RouteAttachment` to finalize parents after count updates and remove them on deletion.
- If it tracks Service refs, Secret refs, or cross-namespace refs, follow the matching helper pattern used by similar handlers
- Declare the resource once in Controller `resource_processor/status_pipeline.rs`.
  Every `ResourceProcessor<K>` requires `ResourceStatus`. Choose the appropriate
  native, route, policy or partitioned implementation. Use `no_status!` only
  for objects without a status field. Service illustrates status without a
  transport projection. For parents or ancestors, also check the protocol
  mappings in `status_ownership::native_status_projection` and `status_diff`.
  Test seeding and the complete versus local views.
- If the resource needs no special logic, still add a minimal `ProcessorHandler<T>` so it participates in the normal processor lifecycle
- For status-computing resources, use the generic `ResourceController` persistence path:
  it captures the raw input resourceVersion before processing and conditionally patches
  `/status` in both bootstrap and runtime. Do not add a per-kind writer or attach a later
  version to previously computed status. See [status persistence](../10-status-management.md#7-status-persistence).
- Preserve other controllers' observed parent/ancestor entries; explicit empty arrays must
  remain serialized when clearing owned lists. Version checks do not replace ownership rules.
- For deployment-dependent status on shared resources, reuse `ControllerStatus<T>`:
  Kubernetes persists `controllers[]` observations while handlers and conf_sync use
  projected native status. Register the local payload validation and retired fields with
  `status_observation`, and check the semantic comparator and CRD envelope tests.
  Never derive Kubernetes persistence from the processed object's local status.
  Cover opposite namespace views, foreign preservation, identity replacement,
  timestamp-only echoes, capacity and FS/etcd native roundtrips.

> **`on_change` runs before `save_to_cache`** (this is intentional; see the Step 10/11 comments in `processor.rs`).
> When `on_change` looks up "the resource currently being processed itself", it **must use `RawStore` (`get_raw_any`)**,
> not `ServerCache` — at this point the current resource has not yet been written to the cache.
> Looking up other resources from within `on_change` (for example, a Gateway looking up routes attached to it) is fine via `ServerCache`.
> Mistakenly using `ServerCache` inside `on_change` to look up itself compiles but returns a stale value at runtime, which is a **subtle correctness bug**.

### 4. Decide Whether It Syncs To Gateway

If the resource must be available on Gateway, update:

- `edgion-gateway/src/conf_sync/conf_client/config_client.rs`

Usually that means:

- add a `ClientCache<T>` field
- initialize it in `ConfigClient::new()`
- register a `ConfHandler<T>` if Gateway runtime needs derived state
- wire `get_dyn_cache()`
- wire `list()`
- wire `apply_resource_change()`
- add any direct accessor helpers if the runtime needs them

If the resource is controller-only, do not add Gateway cache wiring.

### 5. Add Gateway Runtime Handling If Needed

If Gateway must turn the synced resource into runtime state, add or update a handler under the relevant subsystem, for example:

- `edgion-gateway/src/routes/*/conf_handler_impl.rs`
- `edgion-gateway/src/tls/store/conf_handler.rs`
- `edgion-gateway/src/link_sys/runtime/conf_handler.rs`
- `edgion-gateway/src/services/acme/conf_handler_impl.rs`

If the resource is only stored and queried but has no runtime side effects, a dedicated `ConfHandler` may be unnecessary.

### 6. Wire Admin APIs Only If You Need Them

Controller Admin API is explicit, not automatic. If the new resource should support create/update via controller admin endpoints, update:

- namespaced resources: `edgion-controller/src/api/namespaced_handlers.rs`
- cluster-scoped resources: `edgion-controller/src/api/cluster_handlers.rs`

Gateway Admin API read endpoints are also explicit. If the new resource should be listed or fetched from Gateway admin endpoints, update:

- `edgion-gateway/src/api/mod.rs`

### 7. Wire K8s Dynamic Storage If Needed

If the resource should support CRUD in Kubernetes mode through the controller's dynamic writer, update:

- `edgion-controller/src/conf_mgr/conf_center/kubernetes/storage.rs`

This is especially important for custom Edgion CRDs and any new kind that the controller admin API should be able to create or update in K8s mode.

### 8. Add Or Update CRD / API Manifests

For Edgion CRDs, add or update:

- `config/crd/edgion-crd/*.yaml`

For Gateway API resources, prefer the upstream CRD source already tracked under:

- `config/crd/gateway-api/`

Make sure the Rust type definition and manifest agree on:

- group / version / kind
- scope
- schema fields
- status shape

### 9. Add Tests

At minimum, decide which of these you need:

- Rust unit tests near the resource type or handler
- integration tests under `edgion-tests/`
- controller / gateway admin API coverage if you exposed new endpoints
- For a status-computing kind, extend the Controller's generic status transport test
  inventory (checked against `ALL_RESOURCE_INFOS`), checking canonical endpoint/scope and
  raw-version conflict protection. For a non-writing kind, explicitly classify it in that
  inventory instead. New resources inherit the persistence guard without production opt-in.

For route-like or dependency-heavy resources, integration coverage is usually the real safety net.

## Common Failure Modes

- Adding the type in `defs.rs` but forgetting `kind.rs`
- Adding controller processing but forgetting either the shared FileSystem/Etcd spawn list or the Kubernetes spawn path
- Adding Gateway sync but forgetting one of `get_dyn_cache()`, `list()`, or `apply_resource_change()`
- Adding a handler that depends on Gateway / Secret / Service without registering the right requeue path
- Updating Rust types without updating CRD YAML
- Exposing the kind in one admin API but not the other one you expected to use

## Validation

Run the smallest checks that prove the new resource is really wired:

```bash
cargo check --workspace --all-targets
./cicd/checks/check_crd_coverage.sh
./edgion-tests/integration/scripts/integration/run_integration.sh --no-prepare -r <Resource> -i <Item>
```

Also verify that your template resource and the new resource have comparable touchpoints:

```bash
rg -n "ResourceKind::<YourKind>|<YourKind>|<your_resource>" edgion-{resources,controller,gateway,common,tests} config/crd
```

## References

Read these only as needed:

- [add-resource-route-like.md](add-resource-route-like.md)
- [add-resource-controller-only.md](add-resource-controller-only.md)
- [add-resource-plugin-like.md](add-resource-plugin-like.md)
- [add-resource-cluster-scoped.md](add-resource-cluster-scoped.md)
- [../../00-common/03-resource-system.md](../../00-common/03-resource-system.md)
- [../03-config-center/SKILL.md](../03-config-center/SKILL.md)
- [../06-requeue-mechanism.md](../06-requeue-mechanism.md)
- [../../../05-testing/01-integration-testing.md](../../../05-testing/01-integration-testing.md)
- [../../../../docs/zh-CN/dev-guide/add-new-resource-guide.md](../../../../docs/zh-CN/dev-guide/add-new-resource-guide.md)
- [../../../../docs/en/dev-guide/add-new-resource-guide.md](../../../../docs/en/dev-guide/add-new-resource-guide.md)
