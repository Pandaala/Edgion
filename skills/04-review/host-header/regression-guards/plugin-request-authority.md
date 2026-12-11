---
name: plugin-request-authority
description: Use when reviewing current request authority and HTTP/2 compatibility in Gateway plugins.
knowledge_type: regression-guards
---

# HTTP/2 authority in plugin requests

## Conclusion and scope

`PluginSessionHeaderExt::request_authority()` is the borrowed view of the
execution-time authority used by RequestRedirect, OpenID Connect, ForwardAuth
(including HTTPRoute ExternalAuth), RequestAccessPolicy, and Proxy-Wasm
`request.host`. It preserves the port and IPv6 brackets for consumers that need
to emit an authority. RequestAccessPolicy applies its existing hostname
normalization to that view before matching URL candidates.

`RequestInfo.hostname` remains the normalized entry value used for routing.
Ordinary header reads and iteration expose the actual header map. RequestRedirect
returns the existing local 500 result when both its configured hostname and the
request authority are unavailable. Its existing scheme, path, query, and port
rules still select the corresponding parts of `Location`.

## Rationale and evidence

HTTP/2 requests normally carry the authority in `:authority`, which Pingora puts
in the native URI. See [RFC 9113 section 8.3.1](https://www.rfc-editor.org/rfc/rfc9113.html#section-8.3.1).
The pinned Pingora ingress validates the relationship between the ordinary Host
field and the URI. Gateway metadata capture chooses the URI host first. A plugin
that subsequently reads only the ordinary Host field misses a valid authority-only
request even after it matched a route.

The shared accessor borrows a present live Host field and falls back to the
native URI authority only when that field is absent. This preserves plugin-chain
ordering when a configured header modifier updates only Host after ingress
validation. `set_upstream_host` updates Host and any existing URI authority
together. The accessor makes no modifications to the header map and introduces
no allocation or per-request authority cache. Its consumer scope does not
include upstream wire framing or request-target validation.

- `edgion-gateway/src/routes/http/proxy_http/pg_request_filter.rs` builds entry
  metadata before ordinary request plugins execute.
- `edgion-gateway/src/plugins/runtime/traits/header_ext.rs` owns the borrowed
  accessor and `session_adapter.rs` owns the URI and header projection.
- [ForwardAuth execution timing](../../forward-auth/intentional-design/execution-time-authorization-context.md)
  and [OIDC forwarded-host trust](../../oidc/regression-guards/redirect-uri-ignores-untrusted-forwarded-host.md)
  govern the auth consumers.

## Verification and re-evaluation

The HTTP/2 FilterConflict and RequestAccessPolicy integration scenarios send
authority-only requests, assert the negotiated response protocol, and check the
redirect location and host-scoped allow/deny result. Focused Gateway tests cover
borrowing without synthesizing Host, OIDC login and logout with IPv6, an explicit
port, and a comma inside a registered name. They also cover ForwardAuth after a
Host edit, Wasm properties, and the missing-authority redirect.

Verification on 2026-12-11 passed all 260 selected Gateway unit tests and the
workspace format, check, Clippy, and six repository guards. The
`HTTPRoute/Filters/FilterConflict` and `EdgionPlugins/RequestAccessPolicy` wire
suites passed 5 and 16 cases respectively. Their Gateway binary incorporated
the final code for the two wire paths. The later OIDC validator and Wasm test
refinement were verified by the final Gateway unit run.

Re-evaluate if an ingress path changes its authority validation, if the Gateway
changes the ownership of live Host mutations, or if a plugin needs the original
authority after a rewrite.

## Resolution references

- `gw-plug3-02` — request plugins lost the authority of valid HTTP/2 requests.
