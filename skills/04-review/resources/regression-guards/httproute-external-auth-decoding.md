---
name: httproute-external-auth-decoding
description: Review HTTPRoute ExternalAuth format selection, raw fallback and typed secret transport.
knowledge_type: regression-guards
---

# HTTPRoute ExternalAuth format selection and raw fallback

## Conclusion and scope

In `edgion-resources/src/resources/http_route.rs`, `HTTPRouteExternalAuth::deserialize`
keeps the original JSON value in `Upstream` if any top-level key is `backendRef`,
`protocol`, `http` or `grpc`. These markers take precedence even when `target`
and `decision` would otherwise decode as internal ForwardAuth.

## Rationale and evidence

For unmarked input the decoder previously cloned the complete JSON tree to
retain a fallback. `ForwardAuthConfig::deserialize(&value)` now borrows it.
Success yields a boxed `Edgion` config. On failure the original value, including
unknown nested data, moves into `Upstream`. The Controller's
`invalid_external_auth_reason` uses `validation_error()` to flag the affected
rule without losing valid siblings. See the [runtime guard](../../plugin-runtime/regression-guards/gw-plugin-runtime-01-httproute-external-auth-invalid-plugins-never-sealed.md).

## Limits

Initial JSON parsing and owned typed fields still allocate. Typed
`resolvedSecrets` retains its [transport and admin redaction contract](../../admin-api/mandatory-design/gateway-admin-configclient-redaction.md).
Removing the extra clone does not erase credentials or redact arbitrary raw JSON.

## Verification and re-evaluation

`cargo test -p edgion-resources --lib external_auth` passed both tests covering
typed sync and guarded serialization, individual markers mixed with internal
fields, and lossless fallback after a malformed decision. Source inspection
confirms removal of the full-tree clone. The Controller test
`beta_upstream_external_auth_invalidates_only_its_rule` checks sibling isolation
and rejection when no valid rule remains. Recheck these boundaries when changing
the discriminator, ForwardAuth deserialization or fallback ownership.

## Resolution references

- IMPROVE-RESOURCES-02 (confirmed, fixed) — borrow the candidate during format selection.
