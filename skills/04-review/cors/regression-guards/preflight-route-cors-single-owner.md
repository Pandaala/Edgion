---
name: preflight-route-cors-single-owner
description: Use when reviewing CORS preflight ownership; a route-level CORS plugin must run only in the normal route plugin pipeline, while the global handler owns only the no-CORS fallback.
status: fixed
finding_id: change-fix-01
closed: 2026-08-02
knowledge_type: regression-guards
---

# Route CORS Preflight Has One Runtime Owner — FIXED

## Conclusion

When a matched route has an `EdgionPlugins` CORS configuration, the global preflight
handler delegates to the normal route plugin pipeline without running an ad-hoc CORS
instance. The route runtime is the single owner of local preflight responses and queued
pass-through response headers.

This EdgionPlugins conclusion does not imply backendRef-scoped native CORS support.
The [native CORS scope decision](../intentional-design/native-cors-rule-scope.md)
owns that separate boundary and the D0084 correction.

Fix suggestions that de-duplicate every repeated `PendingHeaderOp::Append` pair are **not
accepted**.

## Shared dispatch and separate policies

The gw-plugin-05 review confirmed two required configuration surfaces.
Gateway API tracks standard rule-level CORS. The extension retains regex,
timing, private network access and continuation. The selected design shares
preflight classification, denied 204 writes and owned/borrowed header
insertion in `plugins/http/cors/mod.rs`. A single policy object would have
to encode different validation, credential, Origin, response-phase and
error rules. Keep those decisions in the callers. In particular, the native
wildcard matches textual null while the extension rejects it.

Previously each eligible entry cloned and initialized another CorsConfig
solely for presence detection. `EntryBundle.has_cors` now contributes to
`PluginRuntime.has_cors` by OR across included entries. `route_has_cors`
checks HTTP leaf and ancestor rules and their pinned extension slots.
A match suppresses the global fallback. It does not select a winner among
multiple configured filters or pre-evaluate conditions.

The shared `write_preflight` sends the terminal empty body only after a
successful header write. A rejected header can mean another writer already
claimed the response. Never send a body for that failed attempt. Both native
and plugin filters still terminate, whether the origin matched or failed.

The final gw-plugin-05 Gateway unit run selected `cors`, `preflight`,
`metadata_and_cross_entry_validation_are_rebuilt_for_each_scope` and
`grpc_stage_order_root_then_leaf_for_request_and_response`.
All 85 cases passed, including dispatch, generation reuse, policy masking,
AllOptions, continuation, header-write failure and both filters' wire cases. This
was a unit run without a live shared cache or external gateway. Revisit
if entry caching, scope resolution or response timing changes. See the
[dispatch contract](../../../01-architecture/02-gateway/02-pingora-lifecycle.md)
and [separate cache variation investigation](../../../../tasks/todo/cors-origin-cache-variation.md).

## Core Rationale

**1. Two executions duplicate append-semantics headers**

For `preflightContinue: true`, the ad-hoc instance queued `Vary: Origin` and returned to the
normal pipeline, where the same route CORS plugin queued it again. Set-semantics CORS headers
masked the double execution, but append-semantics headers exposed it on the response.

**2. The route runtime already implements both outcomes**

The regular CORS request filter writes the local 204 response when preflight continuation is
disabled and returns `GoodNext` after queuing headers when it is enabled. A second execution
path is unnecessary and bypasses the runtime's normal ordering, conditions, and logging.

**3. Generic append semantics must remain intact**

Repeated append values are valid and sometimes required for headers such as `Set-Cookie`.
Changing the shared pending-header queue to suppress duplicates would alter unrelated plugin
behavior to hide a CORS ownership bug.

## Fix Suggestions Not Accepted

- De-duplicate all identical queued append operations — changes generic response-header semantics.
- Replace CORS `Vary` append with set semantics — can overwrite an upstream or earlier plugin's other `Vary` tokens.
- Return `Ok(true)` whenever a route CORS config exists — closes pass-through requests without an upstream response.

## Re-evaluation Triggers

Re-open this decision only if:

- Route CORS stops running in the normal request-plugin pipeline.
- The no-CORS preflight fallback is removed or assigned to another component.
- CORS response ownership moves to a precomputed route-level phase that preserves plugin conditions and ordering.

## Reference Cases

- Finding `change-fix-01` — fixed 2026-08-02.
- Finding `change-fix-03` — the former handler-result mapping became obsolete under this fix.
- Finding `gw-http-proxy-req-01` — the preceding pass-through result-mapping fix.
- `edgion-gateway/src/routes/http/proxy_http/preflight_handler.rs`.
- `edgion-gateway/src/plugins/http/cors/plugin.rs`.

## Resolution references

- `change-fix-01` — 2026-08-02.
- `change-fix-03` — 2026-08-02 (obsolete after change-fix-01).
