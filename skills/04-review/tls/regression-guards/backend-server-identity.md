---
name: backend-server-identity
description: Review BackendTLSPolicy authentication, SNI, wildcard direction and probe parity.
knowledge_type: regression-guards
---

# Backend server identity and SNI

## Conclusion and scope

The [Gateway API schema](../../../../config/crd/gateway-api/gateway-api-standard-v1.6.2.yaml)
requires BackendTLSPolicy to keep SNI but use a nonempty list of
`validation.subjectAltNames` as the sole reference identities. When omitted,
authenticate the hostname. `backend_tls_identity_validation_errors` rejects
explicit empty lists. Always require a trusted, valid chain.

## Rationale and evidence

Pingora's default hostname check used to reject URI-only certificates before
the SAN hook ran. The matcher also expanded only policy-side wildcards.
`create_tls_peer` now pairs disabled hostname verification with the prepared
SAN hook. `enforce_backend_mtls` still requires TLS, SNI, chain verification
and client credentials. `connected_to_upstream` requires a passing typed result
before forwarding, including on [pooled connections](backend-tls-pool-isolation.md).
`validate_backend_sans` accepts any matching entry, with exact URI comparison
and one-label DNS wildcards on either side. DNS display text cannot supply a URI.

## Alternatives and limits

AllEndpointStatus uses the same policy via webpki chain verification and SAN
matching. Independent outbound clients retain hostname verification plus pins.
The BoringSSL hook runs after the handshake. It gates HTTP dispatch and does
not provide a handshake-time rejection guarantee. Pingora can pool an HTTP/2
connection before the request callback. A failed identity result still blocks
dispatch on reuse. [Recovery after certificate replacement](../../../../tasks/todo/backend-san-h2-recovery.md)
needs separate live verification.

## Verification and re-evaluation

The gw-infra2-01 run passed 106 targeted Gateway unit tests, including
URI-only and wildcard in-memory TLS handshakes, untrusted roots, expiry,
missing SAN evidence, mTLS and pool isolation. Both BackendTLSSAN cases
and the AllEndpointStatusTls dynamic scenario passed via the shared local
topology and test client. The standard runner stopped at the macOS loopback
alias prerequisite before executing tests. Kubernetes was not exercised.

Recheck peer construction, digest propagation, DNS/URI projection and outbound
verifier changes with the peer pool, backend SAN and outbound client unit tests,
BackendTLSSAN and the AllEndpointStatusTls dynamic scenario.

## Resolution references

- gw-infra2-01 — corrected additive authentication and certificate wildcard direction.
