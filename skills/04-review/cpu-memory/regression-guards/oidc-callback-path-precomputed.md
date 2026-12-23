---
name: oidc-callback-path-precomputed
description: Review OpenID Connect callback and logout paths when GatewayClass path policy changes or a plugin generation is shared.
knowledge_type: regression-guards
---

# OIDC callback path is precomputed — FIXED (gw-plugin-oidc-01)

## Conclusion

`OpenidConnect::try_new` extracts the authored callback path once per source.
`OpenidConnect::with_paths` prepares callback and logout match keys at class
publication. The browser matches the cookie before the Gateway sees the request.
Use the original `redirectUri` path for both setting and expiring the state
cookie, preserving repeated slashes and escape spelling such as `%2f`.
Request code borrows these values. The authorization state stores the URI-safe return path.
The default path policy preserves ordinary semicolon parameters. The shared
`OpenidConnectConfig::callback_cookie_path` validator rejects literal semicolons
and control bytes in the extracted path, so a parameter cannot turn into an
extra Set-Cookie attribute. It excludes query and fragment text.

The former process-wide initialization assumption ceased to hold when
`EdgionGatewayConfig.spec.pathNormalization` became reloadable. An unchanged
plugin source can serve several classes. The class view shares credentials,
outbound client, discovery, caches and refresh coordination across bindings.
The cached source preserves its literals for subsequent class changes.

## Review rule

Check an EGC-only update, including retained plugin candidates. The publisher
must rebind the class from authored inputs before publishing the new routes
and path policy. Old requests keep the previous match keys. Revisit when
callback derivation, cookie serialization or filter sharing changes.

## Verification

Unit tests cover path-only and absolute-URL `redirectUri` values.
`class_callback_and_logout_rebind_without_recreating_oidc_state` covers
different match and wire views with shared plugin state. It does not exercise
a browser cookie round trip or a live identity provider.

## Resolution references

- `gw-plugin-oidc-01` — 2026-08-02.
