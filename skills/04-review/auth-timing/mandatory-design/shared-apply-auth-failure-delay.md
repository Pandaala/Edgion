---
name: shared-apply-auth-failure-delay
description: Use when reviewing HTTP auth plugins for code duplication of the auth-failure delay; documents that the shared `auth_common::apply_auth_failure_delay(delay_ms)` is the single source of truth and lists which plugins must call it directly.
knowledge_type: mandatory-design
---

# HTTP auth plugins — reuse `auth_common::apply_auth_failure_delay`

Under the [cross-cutting unification rule](../../../00-design-rules.md#d-cross-cutting-unification--one-canonical-implementation-per-mechanism),
HTTP auth plugins pass their configured failure delay to the single
`auth_common::apply_auth_failure_delay` implementation in
`edgion-gateway/src/plugins/http/common/auth_common.rs`. A private timer
would bypass the [shared delay bound](../regression-guards/auth-failure-delay-bounds.md).
The wait slows sequential retries and does not limit concurrent requests.

## Compliant plugins (call the shared helper directly)

- `basic_auth/plugin.rs`
- `key_auth/plugin.rs`
- `ldap_auth/plugin.rs`
- `forward_auth/plugin.rs`
- `hmac_auth/plugin.rs`         — F-021 (2026-05-27)
- `jwe_decrypt/plugin.rs`       — F-021 (2026-05-27)
- `jwt_auth/plugin.rs`          — F-021 (2026-05-27)
- `header_cert_auth/plugin.rs`  — gw-plugin-auth-b-02 (2026-08-03)

## Known exceptions (not duplicate logic)

- `openid_connect/callback.rs` defines `OpenidConnect::apply_auth_failure_delay`
  as a one-line instance-method wrapper around `auth_delay(...)`
  (= shared helper aliased on import). It does **not** re-implement the
  `if > 0 { sleep }` body — it delegates. This is a stylistic choice (kept
  because the OIDC plugin has many call sites and the receiver-style
  invocation matches the rest of the impl); do not flag.

## Resolution references

- `plugins-http-F021` — 2026-05-27.
