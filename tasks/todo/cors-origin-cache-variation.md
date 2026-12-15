# Verify CORS cache variation across origins

## Meta

| Key | Value |
|-----|-------|
| Created | 2026-12-15 |
| Status | pending |
| Type | bugfix |
| Priority | P2 |
| Issue | gw-plugin-05 follow-up |

## AI guide summary

Both Gateway CORS filters skip their Vary append for denied and missing
origins. A shared cache could reuse such a response for an allowed origin.
Verify cacheability and observable behavior before changing wire policy.

## Scope and acceptance

- Exercise a cacheable GET through a shared cache with no upstream Vary,
  warming first with a denied or absent Origin and then an allowed one.
  Repeat in reverse and with an existing Vary token. Record actual cache hits.
- Compare native `GapiCorsFilter` and EdgionPlugins `Cors` for explicit
  allowlists, wildcard, null, and credential-dependent reflection. Account
  for plugin timing headers and request-stage versus response-stage reads.
- Decide which variants require Origin in Vary and document the evidence.
  Treat preflight and ordinary responses separately. Preserve upstream
  tokens and unrelated append semantics. Add regression tests and update
  user docs if response behavior changes.
- Keep admission rules, origin matchers and extension capabilities separate.
  See the [dispatch contract](../../skills/01-architecture/02-gateway/02-pingora-lifecycle.md).
