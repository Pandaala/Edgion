---
name: proxy-rewrite-static-validation
description: Review ProxyRewrite Host, static URI and request header validation before publication.
knowledge_type: regression-guards
---

# ProxyRewrite validates static rewrites before publication

## Conclusion and scope

For enabled ProxyRewrite entries, `ProxyRewriteConfig::prepare` checks the literal
`host` with `HeaderValue` and `is_valid_host_authority`. A static `uri` requires
a leading slash and a valid `PathAndQuery`. Reject fragments explicitly because
the parser can drop them. Every add, set and remove name must pass the shared
HTTP token predicate and 256-byte bound. Check the configured add/set value as
a header value even alongside variables, whose markers are legal header bytes.
Diagnostics identify fields and indices without echoing input.

## Rationale and evidence

Previously only conflicts and compiled plans were checked. A bad Host or
header write could fail in the session adapter, then `run_request` continued
with that mutation missing. An invalid removal name generally matches nothing.
The [resource status contract](../../../01-architecture/05-resources/13-edgion-plugins.md)
and [constructor rules](../../../00-design-rules.md#y-schema--validation-strictness)
apply at both ends. Controller validation reaches `prepare` through
`EdgionPlugin::validation_error` and `check_fields`. Gateway validation and
`ProxyRewrite::create` via `precompile` share it. Under default policy an invalid
update results in `Accepted=False` and the sealed runtime returns 500 until repair.

## Alternatives and limits

Keep [variable substitution](proxy-rewrite-path-token-boundaries.md) at request
time. A template can supply the leading slash. This check does not guarantee
that every expansion, regex replacement or appended request query will parse.
Preserve add/set/remove ordering and [trusted framing choices](../../http-body/intentional-design/plugin-authored-request-framing-is-trusted.md).
The list limits and duplicate policy of [Gateway API modifiers](header-modifier-validation.md)
do not apply here.

## Verification and re-evaluation

Before the fix, the new Host, URI and header rejection tests failed while the
valid configuration test passed. After the fix, `cargo test -p edgion-resources
--lib plugin_configs::proxy_rewrite` passed all 28 tests. The
`ProxyRewriteHostDynamic` scenario covers invalid static Host publication and
recovery. Recheck if the variable syntax, request-target parser, Host policy or
invalid-update policy changes.

## Resolution references

- `res3-05` fixed in `edgion-resources/src/resources/edgion_plugins/plugin_configs/proxy_rewrite.rs`.
