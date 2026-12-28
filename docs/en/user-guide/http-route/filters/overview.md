# HTTPRoute Filters

Filters let you modify or act on a request as it flows through an HTTPRoute rule — rewriting headers, redirecting, mirroring traffic, enforcing authentication, rate limiting, and more. Edgion supports two families of filters: the **standard Gateway API filters** and the **Edgion extension plugins** attached through `ExtensionRef`.

## The two filter families

### Standard Gateway API filters

These are part of the Gateway API specification and are configured inline in `rules[].filters` (or `rules[].backendRefs[].filters`) with a `type` field:

| Filter `type` | What it does | Stage |
|---------------|--------------|-------|
| `RequestHeaderModifier` | Set, add, or remove request headers before forwarding | Request |
| `ResponseHeaderModifier` | Set, add, or remove response headers before returning | Response |
| `RequestRedirect` | Return a 301/302/303/307/308 redirect instead of proxying | Request (terminating) |
| `URLRewrite` | Rewrite the request hostname and/or path before forwarding | Request |
| `RequestMirror` | Copy a fraction of traffic to a second backend (fire-and-forget) | Request (non-blocking) |
| `CORS` | Configure cross-origin access in `rules[].filters` only | Request for preflight, response for ordinary requests |

Native `CORS` appends `Vary: Origin` to ordinary proxied responses and preserves existing upstream cache dimensions. This lets caches distinguish requests with a missing or denied origin from requests with an allowed origin.
With `allowOrigins: ["*"]` and `allowCredentials` false or omitted, allowed ordinary requests always receive `Access-Control-Allow-Origin: *`, even with `Cookie` or `Authorization`. With credentials enabled, the gateway echoes the allowed origin.

When using either CORS filter with [ResponseCache](edgion-plugins/response-cache.md) and `sharePublicGet: true`, include `{type: header, name: origin}` in `vary`. Otherwise, responses with `Vary: Origin` bypass shared storage.

A minimal example that injects a header:

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: example-route
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api/
      filters:
        - type: RequestHeaderModifier
          requestHeaderModifier:
            set:
              - name: X-Gateway
                value: edgion
      backendRefs:
        - name: api-service
          port: 8080
```

### Edgion extension plugins (via ExtensionRef)

The `EdgionPlugins` custom resource provides [extended CORS](edgion-plugins/cors.md), JWT/Basic/Key/LDAP/HMAC auth, rate limiting, IP restriction, mocking, proxy rewrite, DSL scripting, and more. You attach it to a route with the standard Gateway API `ExtensionRef` filter:

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: api-route
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api/
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: api-guard
      backendRefs:
        - name: api-service
          port: 8080
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: api-guard
  namespace: production
spec:
  requestPlugins:
    - type: Cors
      config:
        allowOrigins: "https://app.example.com"
```

The full plugin catalog lives under [Edgion extension plugins](./edgion-plugins/README.md).

If a well-formed `ExtensionRef` names an unsupported group or kind, the Route reports
`ResolvedRefs=False` with reason `InvalidKind`. The rule keeps its match priority.
A rule-level reference returns HTTP 500 for matching requests. A reference in
`backendRefs[].filters` returns HTTP 500 only when that backend is selected.
Other backends keep their configured weights. To restore forwarding, point the
filter at an `edgion.io/EdgionPlugins` resource in the namespace of the Route that declares it.

## Filter scope

Filters can be declared at two scopes:

| Scope | Where | Applies to |
|-------|-------|-----------|
| Rule scope | `rules[].filters` | Every request matching the rule |
| BackendRef scope | `rules[].backendRefs[].filters` | Only requests routed to that backend |

BackendRef-scoped filters are useful for canary deployments — for example, adding an `X-Canary` header only on the requests sent to the canary backend.

An `EdgionPlugins` resource referenced from `backendRefs[].filters` must not contain an enabled
`DirectEndpoint`, `DynamicInternalUpstream`, `DynamicExternalUpstream`, `RegionRoute`, or `Canary`
request plugin. These plugins select an upstream before backendRef filters run. The Controller
marks the rule invalid, and the Gateway rejects the reference if it reaches runtime. Attach
upstream-selection plugins at rule, Gateway, or global scope instead.

A rule-level `RequestRedirect` is a terminal route action. Its rule must omit
`backendRefs`; the Kubernetes CRD rejects a rule that combines both.

## Mutual exclusion: URLRewrite vs RequestRedirect

`URLRewrite` and `RequestRedirect` are **mutually exclusive** and cannot appear in the same rule. The conflict is detected at three levels:

1. Both appear in `rule.filters`.
2. Both appear in one `backendRef.filters`.
3. One appears in `rule.filters` and the other in `backendRef.filters` (cross-level).

A rule that violates this is marked `PartiallyInvalid`: that rule is disabled, but the other valid rules in the HTTPRoute keep working.

## Execution order

When a request picks up filters from global config, the route rule, and a backendRef, they run in a defined precedence and across defined proxy phases. See [Plugin Composition and Execution Order](./plugin-composition.md) for the full model, including how `ExtensionRef` plugins interleave with standard filters.

## Related documents

- [Plugin Composition and Execution Order](./plugin-composition.md)
- [HTTPRoute Overview](../overview.md)
- [RequestHeaderModifier](./gateway-api/request-header-modifier.md)
- [Edgion extension plugins](./edgion-plugins/README.md)
