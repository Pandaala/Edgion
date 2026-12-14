---
name: review-security
description: Review knowledge for security, grouped by decision type.
---

# security review knowledge

Read [routing and classification](../knowledge-routing.md) before adding or moving a rule.
Search these pages by behavior, symbol, or finding ID; revalidate historical evidence
before applying a decision to current code.

## Mandatory design

- [Fail-closed error body must not leak internal plugin/failure detail](mandatory-design/fail-closed-error-body-no-internal-detail.md)
- [Security Iron Rules](mandatory-design/iron-rules.md)
- [Secret Header Values Must Be Sensitive — FIXED](mandatory-design/secret-header-values-must-be-sensitive.md)

## Intentional design

- [Auth Identity Headers Overwrite Written Names Only — ACCEPTED-TRADEOFF](intentional-design/auth-identity-headers-overwrite-written-names.md)
- [Residual credential copies are retained without a broad ownership rewrite](intentional-design/credential-copy-retention.md)

## Regression guards

- [Work-directory probe ownership](regression-guards/work-directory-probe-ownership.md)

- [Authentication claim header projection is precompiled and deterministic](regression-guards/auth-claim-header-projection.md)
- [Deferred credential Connection nominations fail before materialization](regression-guards/deferred-credential-connection-nomination.md)
- [Credential material Debug redaction](regression-guards/credential-material-debug-redaction.md)
- [Authentication challenge realm quoted strings](regression-guards/auth-challenge-realm-quoted-strings.md)
- [AI backend ReferenceGrant decisions are enforced through dispatch](regression-guards/ai-backend-referencegrant-enforced-through-dispatch.md)
- [Anthropic translated responses rebuild their headers](regression-guards/anthropic-translated-responses-rebuild-headers.md)
- [Elasticsearch bulk NDJSON index-action header — serde_json construction](regression-guards/es-ndjson-index-header-serde-json.md)
- [File-backend `namespace` path traversal — FIXED (fr-csync-01, 2026-05-29)](regression-guards/file-backend-namespace-path-traversal.md)
- [Gateway and route plugin annotations are same-namespace](regression-guards/gateway-stream-plugins-same-namespace.md)
- [L4 Relay Upstream Connect Timeout — FIXED](regression-guards/l4-relay-connect-timeout.md)
- [L4 Relay Idle Timeout — NOT-AN-ISSUE](regression-guards/l4-relay-idle-timeout.md)
- [Proxy-Wasm Runtime Hardening](regression-guards/proxy-wasm-runtime-hardening.md)
- [`lint_rbac_policy` dangerous-grant check covers `watch` — FIXED (m1-01, 2026-05-29)](regression-guards/rbac-lint-watch-dangerous-grant.md)
- [Each Wasm plugin runtime verifies its configured integrity pin](regression-guards/wasm-cache-key-includes-sha256-pin.md)

## Review evidence

- [Credential copy ownership and release boundaries](review-evidence/credential-copy-ownership.md)
