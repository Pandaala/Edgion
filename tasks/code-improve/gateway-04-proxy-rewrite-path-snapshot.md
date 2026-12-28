# IMPROVE-GATEWAY-04 — Skip unused path snapshots in ProxyRewrite

- **ID** IMPROVE-GATEWAY-04
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-gateway/src/plugins/http/proxy_rewrite/plugin.rs:246,344,752-798`

## Summary

Avoid copying the request path for configurations that cannot substitute it.

## Details

After host admission and JSON processing, `run_request` always copies the logical path and compares the wire path, saving another string when the views differ. Only URI or regex URI rewriting and add/set header substitutions need this state. Method-only, host-only, JSON-only and remove-only rules still take the snapshot.

## Impact

An eligible invocation copies a nonempty path once or twice even when no later operation reads the copy. The cost scales with path length.

## Suggested fix

Determine path demand once during construction using the effective URI, regex and nonempty add/set configuration. Skip only path preparation and capture work when no consumer exists. Keep a single execution sequence for body, URI, Host, method and header operations, including removals and existing diagnostics. Keep the original pre-rewrite views for every possible substitution.

## Acceptance and verification

- Add method-only and remove-only tests that forbid logical and wire path getter calls and still assert the intended mutation. Cover Host and body-only rules including failure ordering.
- Run `cargo test -p edgion-gateway --lib proxy_rewrite`. Preserve differing wire/logical paths, original query, regex misses, captures and `$uri` substitutions in add/set headers after URI changes.

## Notes

See `skills/04-review/plugin-runtime/regression-guards/proxy-rewrite-path-token-boundaries.md`. Keep the existing template dialect and URI accessors.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
