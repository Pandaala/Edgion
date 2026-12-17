---
name: safe-method-cookie-reuse
description: Review CSRF token reuse across concurrent safe requests and signing key changes.
knowledge_type: regression-guards
---

# Safe-method cookie reuse

## Conclusion and scope

GET, HEAD and OPTIONS leave a valid CSRF cookie untouched. Missing, malformed,
expired and incorrectly signed tokens trigger issuance through the existing
[append path](set-cookie-append.md). Reuse never extends the original lifetime.

## Rationale and evidence

Unconditional issuance could replace the cookie between preparing a POST header
and sending the request, causing a mismatch 401. In
`edgion-gateway/src/plugins/http/csrf/plugin.rs`, `Csrf::run_request` reads
`token_name` through `get_cookie_ref`. Both branches use `valid_token` to decode
and verify against the current key and configured lifetime. Unsafe methods
still require exact header and cookie equality after any configured origin checks.

## Limits and verification

Concurrent first visits without a token can still issue different cookies.
Revisit reuse if session binding, refresh or key overlap is introduced.
An externally planted valid token can persist until expiry. See the optional
[origin policy](request-origin-policy.md).

`cargo test -p edgion-gateway --lib plugins::http::csrf` passed 21 tests,
including valid, malformed and prior-key cookies on all three safe methods
and the inclusive lifetime boundary. The static suite exercises GET between
issuance and POST. CsrfSecretRotation sends the old cookie after a key change.

## Resolution references

- gw-plugin-07, safe-method rotation corrected. Origin checks are covered separately.
