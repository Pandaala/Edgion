---
name: wildcard-depth-gateway-api-vs-rfc6125
description: Review Gateway API listener ownership, EdgionTls attachment and single-label certificate coverage independently.
knowledge_type: regression-guards
---

# Wildcard depth for listeners and certificates

## Conclusion and scope

The [vendored Gateway API listener contract](../../../../config/crd/gateway-api/gateway-api-standard-v1.6.2.yaml#L2623)
defines `*.example.com` as a suffix match at any subdomain depth. It excludes
`example.com` itself. Route hostnames and listener ownership use this rule.
Certificate DNS wildcards cover exactly one leftmost label (RFC 6125 §6.4.3).

| Listener hostname | EdgionTls host | Overlap |
|---|---|---|
| `*.internal` | `api.internal` | Yes, the exact certificate name is indexable |
| `*.example.com` | `deep.shop.example.com` | Yes, the exact certificate can serve the deeper name |
| `*.example.com` | `*.shop.example.com` | Yes, for one label below `shop.example.com` |
| `*.shop.example.com` | `*.example.com` | No, the certificate wildcard ends one level too early |
| `deep.shop.example.com` | `*.example.com` | No, the certificate cannot cover the deeper name |

## Rationale and evidence

For `res-02 follow-up B`, the Controller previously accepted `api.internal` on
`*.internal`, but Gateway publication ignored a failed certificate-matcher
insertion. `rfc6125_hostname::canonical_key` requires at least two labels in the
wildcard suffix. A missing named owner made an unnamed listener eligible instead.
The same certificate matcher also limited listener wildcard depth to one label.

- In Controller `handlers/route_utils.rs`, `edgion_tls_hosts_intersect` gates
  both parent status and `resolve_edgion_tls_grants`. An exact listener must
  match a declared certificate pattern. For a wildcard listener, the declared
  host must lie within its suffix scope. A symmetric Route intersection alone
  would wrongly admit the fourth row above.
- In Gateway `runtime/matching/tls.rs`, resolve ownership on the current
  `ListenerKey` using the Gateway API hostname radix. Prefer exact names, then
  the longest matching wildcard suffix, then an unnamed listener. Distinguish
  an indexing failure from an ordinary miss. Skip invalid listener patterns
  before recording grants. If the radix cannot be built, withhold that
  physical key including its fallback. An IP fallback SNI can still select
  an unnamed listener. Keep namespace checks and
  [exact attachment authorization](edgion-tls-incremental-atomic-publication.md)
  on the captured snapshot, including frontend client validation.
- In `edgion-common/src/tls_validation.rs`, `validate_cert` checks wildcard
  syntax with `is_valid_san_pattern` before SAN comparison. In Gateway
  `tls/store/cert_matcher.rs`, `match_eligible_sni` uses the shared
  `rfc6125_hostname::lookup` to try exact names before a one-label wildcard.
  An attachment alone grants no coverage for a deeper SNI. Keep this boundary
  for frontend overlays and native certificate selection too.

## Verification and re-evaluation

For `res-02 follow-up B`, the Controller EdgionTls and route utility tests
passed, including parent status and grant projection with and without a
competing unnamed listener. Both Algo hostname matcher suites passed.
The `frontend_overlay_ownership` integration test exercised the production
Pingora/BoringSSL callback over a Unix stream pair with TLS 1.2 and manually
published grants. It confirmed the named leaf (serial 33) for `api.internal`
with and without competition, then the fallback leaf (44) after changing
the named listener. The deep exact leaf (66) served with ordinary TLS and
authenticated mTLS. An anonymous mTLS client and a wildcard-only certificate
for that deep SNI failed. This test checks the peer serial with server trust
verification disabled. It does not exercise cross-process configuration sync.

Check parent status and the projected grant, then the actual certificate
presented by the handshake. A matching listener alone cannot establish which
certificate was served. Exercise mixed case, competing names, listener changes
with old grants, and an exact deep name separately from a wildcard-only
certificate. Revisit on changes to Gateway API hostname rules, TLS wildcard
validation, frontend policy selection, or listener publication and fallback.

## Resolution references

- `res-02 follow-up B` — separate listener suffix matching from certificate coverage.
- `g8-006` — 2026-05-15 documentation of Route and certificate wildcard depth.
- `tls-01` — 2026-05-19 single-label SNI certificate wildcard selection.
- `tls-05` — 2026-05-20 invalid wildcard syntax such as `*.*.example.com`
  reports `InvalidSanPattern`. The unused `EdgionTls::matches_hostname` and
  `wildcard_match` helpers were subsequently removed. Verify the live Algo
  matcher and Common validator when reviewing these patterns.
