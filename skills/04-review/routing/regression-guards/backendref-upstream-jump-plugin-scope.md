---
name: backendref-upstream-jump-plugin-scope
description: Use when reviewing upstream-selection request plugins attached through an HTTPRoute or GRPCRoute backendRef ExtensionRef.
knowledge_type: regression-guards
---

# BackendRef upstream-jump plugin scope

## Conclusion and scope

An enabled `DirectEndpoint`, `DynamicInternalUpstream`, `DynamicExternalUpstream`,
`RegionRoute`, or `Canary` request plugin cannot run through an HTTPRoute or
GRPCRoute `backendRefs[].filters.ExtensionRef`. Those plugins publish an upstream
jump, but backendRef request filters run only after a backend has been selected.
The Controller marks the affected rule invalid; the Gateway independently
rejects the referenced plugin runtime before executing it. Disabled entries do
not trigger this restriction. Rule, Gateway, and global scopes retain their
existing upstream-selection behavior.

When a Route has a valid sibling rule, the offending rule is dropped with
`PartiallyInvalid=True` and the attachment remains eligible. Only an attachment
with no surviving rule is rejected. The pre-existing backend-scoped WAF and
RequestId ownership errors retain their separate route-wide status behavior.

## Root cause and correction

The HTTP upstream path checked `ctx.jump` before `select_http_backend`, then
ran the selected backend's request plugins. A backend-scoped publisher could
write a jump after the dispatch decision. The first attempt continued with
the original backend; a later HTTP retry could encounter a retained Direct or
External jump at the earlier check. The gRPC selector likewise ran backend
plugins after selection and had no jump-consumption branch.

`EdgionPlugin::publishes_upstream_jump` and
`is_upstream_jump_plugin_type` provide one classification for Controller and
Gateway. `backend_request_scope_extension_ref_error` examines active source
entries during HTTPRoute and GRPCRoute validation. `PluginRuntime` records the
classification when compiling enabled request filters, including shared entry
bundles. `ExtensionRefFilter` checks it on the backend-scoped path before
request execution; its silent resolution path uses the same boundary.

The shared jump classification also includes `GraphqlOperationRouter`.
Its stricter [HTTPRoute rule contract](graphql-operation-router-declared-backends.md)
is checked before the generic jump check in `route_utils.rs`. At backendRef
scope it invalidates only the affected rule. This does not prohibit ordinary backendRef
request or response filters, and it does not infer that arbitrary DSL or Wasm
behavior publishes a jump. A new jump publisher must join the shared
classification and the scope tests.

## GRPCRoute validation cost

Controller `handlers/grpc_route.rs` used to run `find_invalid_rule_indices`
over the whole route inside each per-rule plugin check, even without filters.
Each parse and status pass now creates its own `GrpcRuleValidation` borrowing
one immutable route. Delegation, route-wide scope, per-rule classification and
status diagnostics share the lazy, sorted static indices and ExtensionRef view.
Ordinary parse skips the static scan. Never carry the view between updates.

Register valid dependencies before the static-invalid return. Keep delegation
and plugin failures out of static membership so diagnostic priority and
route-wide WAF/RequestId checks are preserved. Publish the sorted union in
`spec.invalid_rule_indices`. Authored field filtering still visits other rules,
so the scan bound does not establish linear total runtime. Re-evaluate if rule
mutation, dependency registration or plugin inspection moves between phases.

## Verification and re-evaluation

The focused Controller test covers each of the original five types as enabled and
disabled. The Gateway test checks that a compiled jump publisher is rejected
through a backend-scoped ExtensionRef. HTTPRoute and GRPCRoute two-rule status
tests guard sibling preservation. Re-evaluate if backendRef filters move
before backend selection, a bounded late-selection lifecycle is designed, or
another plugin gains the jump setter.

For IMPROVE-CONTROLLER-01, the pre-fix test counter measured 5 and 50 full
static scans per status pass for one and 16 ordinary rules. Delegating routes
used 5 and 35 scans during parse and 6 and 51 during status. After the fix,
`cargo test -p edgion-controller --lib grpc_route` passed all 64 tests.
`static_scans_are_bounded_per_grpc_validation_phase` confirmed zero ordinary
parse scans, one delegation parse scan and one status scan at both sizes.
The mixed-rule test exercises plugin-driven
requeue, partial status, serialized indices, delegation repair and child
requeue. These are in-process checks, not live hot-reload or latency measurements.

## Resolution references

- `define-backendref-upstream-selection-plugin-semantics` — reject upstream-jump plugins at backendRef scope.
- `IMPROVE-CONTROLLER-01` — reuse static GRPCRoute validation within each Controller phase.
