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
dispatch on reuse. Keep this per-assignment check even when the connector
retires a rejected connection, as other streams may already be assigned.

### HTTP/2 recovery after certificate rotation

The gw-infra2-01 follow-up (`backend-san-h2-recovery`) reproduced delayed
recovery with Edgion `f0b0d79cb` and locked Pingora `9eb88ed`. The H2 proxy
released a live connection after `connected_to_upstream` returned
`InvalidCert`. Rotating the origin certificate alone leaves the pool key
and the old handshake digest unchanged.

On 2026-12-29 a local BoringSSL Gateway and Controller used one H2 origin,
two leaves from one trusted CA, fixed SNI and an explicit DNS SAN. After
rotation to the matching leaf, all 25 probes over 6.38 seconds returned
500 with `BackendTlsSanValidationFailed`. The rejected connection received
zero application requests. After traffic stopped, the three-second test
idle timeout expired and the next probe succeeded. H1 recovered on the
first post-rotation probe.

An isolated build of the same Edgion revision with only the H2 runtime
change on top of `9eb88ed` called `mark_shutdown()` on the rejected
connection before release. The initial mismatch still returned 500 with
zero origin requests. The first H2 probe after rotation succeeded at
265 ms including a 250 ms probe interval. The new connection served streams
1, 3 and 5. H1 again recovered on the first probe. A matching SAN on an
untrusted self-signed leaf failed during the handshake with no dispatch.
These are local results, pending adoption in the locked build.

Track [adoption of the fork fix](../../../../tasks/block/adopt-pingora-h2-certificate-rejection.md)
separately. Recheck rotation when the locked H2 hook, shutdown handling or
pool selection changes.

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
