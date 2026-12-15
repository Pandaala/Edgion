---
name: cors-extension-ref-scan-skips-malformed-entry
description: Use when reviewing CORS preflight ExtensionRef scanning; malformed entries must not hide a later valid EdgionPlugins CORS reference.
status: fixed
finding_id: gw-http-proxy-req-02
closed: 2026-08-02
knowledge_type: regression-guards
---

# CORS ExtensionRef Scan Skips Malformed Entries — FIXED

## Conclusion

`refs_have_cors` scans the request-pinned ExtensionRef slots. Missing or
unresolved targets contribute no plugin. A later valid runtime with
`has_cors()` still counts. The HTTPRoute compiler validates complete keys,
and invalid-reference gates can reject the request before preflight.
Skipping a slot during presence detection does not bypass those gates.

Historically, using `?` in the raw filter scan stopped at a missing
`extension_ref`. The current scan uses `flatten().any(...)` over resolved
slots. Keep the malformed-slot and invalid-key tests in
`pg_request_filter_test.rs`. Do not add request-path tracing or rely on
Kubernetes admission for file and etcd inputs.

## Re-evaluation Triggers

Re-open this decision only if:

- CORS preflight configuration stops being discovered by scanning route `ExtensionRef` filters.
- FileSystem and etcd ingestion gain an equivalent mandatory structural admission boundary.

## Reference Cases

- Finding `gw-http-proxy-req-02` — fixed 2026-08-02.
- `edgion-gateway/src/routes/http/proxy_http/pg_request_filter.rs`.
- `skills/04-review/resources/intentional-design/schema-validator-non-k8s-asymmetry.md`.

## Resolution references

- `gw-http-proxy-req-02` — 2026-08-02.
