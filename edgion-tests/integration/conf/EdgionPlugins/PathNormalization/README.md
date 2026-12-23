# PathNormalization Integration Tests

Tests end-to-end URI path normalization behavior: percent-encoding decode, double-slash collapse,
dot-segment removal, and path-parameter stripping (`;param`). Covers both the routing layer
(HTTPRoute matching on normalized path) and the `RequestRestriction` plugin (Path vs RequestPath
source semantics).

**Host:** `path-norm.example.com`  
**Gateway port:** `31180` (reuses `edgion-plugins-gateway`)

---

## Files

| File | Resource | Purpose |
|---|---|---|
| `01_EdgionPlugins_request-restriction-path-deny.yaml` | `EdgionPlugins/path-norm-request-restriction-deny` | RequestRestriction with `Path` + `RequestPath` deny rules (StripDotAndEmpty) |
| `HTTPRoute_default_path-normalization.yaml` | `HTTPRoute/path-norm-route` | Routes for scenario 01 (StripDotAndEmpty) |
| `PreserveParam/02_EdgionPlugins_preserve-path-parameters.yaml` | `EdgionPlugins/path-norm-preserve-param` | RequestRestriction for scenario 02 (ordinary parameter preservation) |
| `PreserveParam/HTTPRoute_preserve-path-parameters.yaml` | `HTTPRoute/path-norm-preserve-route` | Routes for scenario 02 (ordinary parameter preservation, host: `path-norm-preserve.example.com`) |
| `ForwardView/03_HTTPRoute_default-normalized-forward.yaml` | `HTTPRoute/forward-view-default` | Default (no annotation) route for scenario 03, host: `path-fwd-default.example.com` |
| `ForwardView/03_HTTPRoute_annotation-raw-true.yaml` | `HTTPRoute/forward-view-raw` | `forward-raw-path: "true"` route for scenario 03, host: `path-fwd-raw.example.com` |
| `ForwardView/03_HTTPRoute_annotation-norm-false.yaml` | `HTTPRoute/forward-view-norm-override` | `forward-raw-path: "false"` route for scenario 03, host: `path-fwd-norm.example.com` |

## Current contract

Run PathNormalization, PathNormalization/ForwardView and PathNormalization/PreserveParam
against the normal test listener. These exercise unreserved decoding, duplicate
slash handling, dot segments with parameters, frozen request targets, wire escaping,
explicit raw and normalized route overrides and terminal URLRewrite.

The independent path policy is set on EdgionGatewayConfig.spec.pathNormalization.
Default forward requests retain encoded slash and escape backslash as %5C.
The dynamic test path_policy_reload_pins_routing_and_separator_disposition in
the Gateway unit suite updates only EGC between the early hook and main filter
and checks route selection, HTTP 400 and a query-preserving 307 on real sessions.
The shared listener publication test covers a conflicting owner and recovery.
See the [operator guide](../../../../../docs/en/path-normalization.md) for the
full settings and the migration example.
