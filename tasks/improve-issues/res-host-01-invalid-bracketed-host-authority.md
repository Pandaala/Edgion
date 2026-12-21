# res-host-01: Shared Host validation accepts malformed bracketed addresses

- **Category**: design-error
- **Severity**: P3
- **Scope**: shared resource validation and Gateway callers
- **Location**: `edgion-resources/src/common/host_authority.rs` (`parse_host_authority`, `is_valid_host_authority`)

## Evidence

Set `host` on an otherwise default `ProxyRewriteConfig`. A local Rust check
against the workspace build produced the following results.

| Host | `is_valid_host_authority` | `strict_header_authority` | `check_fields()` | `precompile()` |
| --- | --- | --- | --- | --- |
| `[invalid]`, `[]`, `a[b]` | true | None | None | true |
| `[::1]:80`, `host:443` | true | Some | None | true |
| `bad host`, `host:65536` | false | None | Host error | false |

`http::uri::Authority` accepts all three malformed examples. The shared parser
checks userinfo, a nonempty host and optional port bounds, but never checks
that brackets enclose a valid IP literal and span the entire host. The stricter
header-derived path already checks IPv6 syntax and DNS labels.

## Impact and boundaries

- `ProxyRewriteConfig::prepare` uses the shared predicate for static `host`.
  The validation added for `res3-05` therefore accepts these examples.
  `ProxyRewrite::rewrite_host` calls `set_upstream_host`. The session adapter's
  `set_host_value` parses `http::uri::Authority` directly and can write the
  malformed Host into the request. No upstream response was tested.
- `DynamicExternalUpstreamConfig::check_fields` uses the same predicate for
  target `overrideHost`. Verify the change with an otherwise valid target.
- Gateway `OpenidConnect::request_host` checks the request authority when
  expanding a path-form `redirectUri` or `postLogoutRedirectUri`. Absolute
  URLs skip that expansion. Reachability through a live listener was not tested.

## Suggested fix and acceptance

1. Validate bracket placement and literal syntax once in the shared parser.
   Decide explicitly whether IPvFuture and scoped IPv6 addresses are supported.
   Preserve existing unbracketed names, port rules and the stricter
   `hostFromHeader` policy.
2. Cover all three malformed hosts with and without ports, valid bracketed
   IPv6, ordinary names, userinfo, port zero and out-of-range ports. Check
   Controller validation and Gateway construction for both static plugins.
   Keep diagnostics free of configured values.
3. For path-form OIDC targets, check that a rejected authority yields
   `MissingRedirectHost` for login and omits the `post_logout_redirect_uri`
   parameter from the identity provider logout URL. Verify that both absolute
   URLs and valid registered names containing a comma retain their behavior.
4. Verify a corrected ProxyRewrite update restores normal forwarding.
