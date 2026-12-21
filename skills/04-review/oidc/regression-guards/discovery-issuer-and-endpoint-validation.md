---
name: oidc-discovery-issuer-and-endpoint-validation
description: Review OIDC provider transport, issuer identity, and discovery cache admission.
knowledge_type: regression-guards
---

# OIDC discovery issuer and endpoint validation

## Conclusion and scope

`OpenidConnectConfig::validate_provider_urls` validates `discovery`, an explicit
`introspectionEndpoint`, and the expected metadata issuer at shared admission
and Gateway construction. The issuer is the exact `discoveryIssuer` value or
the literal prefix before the final `/.well-known/openid-configuration`.
Other paths require an explicit issuer. Query and fragment components are
forbidden in issuer identifiers. Preserve tenant paths, case and trailing
slashes when comparing the original strings.

`build_discovery_validator` captures this identity and `allowInsecureHttp`
for the plugin generation. Before publication, the document's `issuer` must
match exactly. The JWKS URL and all nonempty authorization, token, UserInfo,
introspection, revocation and end-session URLs must pass the same absolute
HTTPS URL check as configured endpoints, even if currently unused or overridden.
Required endpoints retain their presence checks. Separate HTTPS hosts are valid.

## Rationale and evidence

Previously the config accepted either scheme by prefix and the document
validator checked only field presence. A cleartext token endpoint could expose
credentials even with HTTPS discovery. A different issuer could supply the
default token identity and key source. See [OpenID Connect Discovery §§3–5](https://openid.net/specs/openid-connect-discovery-1_0.html#ProviderMetadata)
and [RFC 7662 §4](https://www.rfc-editor.org/rfc/rfc7662.html#section-4).

Both prewarm and lazy loads use `JwksProvider::fetch_and_validate_discovery`.
An invalid identity or URL returns the data-free discovery `InvalidDocument`
failure before caching or key retrieval. Preserve [failure backoff](discovery-failure-backoff.md)
and [error projection](dependency-error-projection.md).

## Alternatives and limits

Explicit `allowInsecureHttp: true` permits HTTP for isolated deployments.
Matching the issuer cannot authenticate a cleartext response. The exception
does not disable issuer comparison, [dial-time egress](dial-time-egress-policy.md)
or [HTTPS client policy](outbound-tls-policy-construction-fails-closed.md).
`tls.verify: false` does not opt into HTTP. Token claim `issuers` (including
an empty list) and downstream callback URLs have separate semantics.

## Verification and re-evaluation

The 29 focused resource tests passed, including secure defaults, explicit
opt-in, invalid URLs, issuer derivation and configuration round trips.
The 231 focused Gateway tests passed with `--include-ignored`, including
schema/runtime agreement, all seven endpoint fields, cold JWKS refusal,
failure replay and exact issuer comparison. Both CRD coverage suites passed.
`test_oidc_egress.sh` passed ten phases with rebuilt binaries. An HTTP token
endpoint and a mismatched issuer each produced a fixed 502 before redirect.
Valid hot replacements restored authenticated requests with both ordinary and
SAN-pinned clients. The eight OpenidConnect cases and `OidcSessionExpiry`
passed via the shared stack helper and test client. The macOS runner's
preflight required extra loopback aliases for other suites, so the wrapper
itself and live Kubernetes deployment were not verified.

Recheck admission, cold JWKS fetch, issuer equality and hot replacement
when changing provider endpoints, URL
parsing, prewarm, cache ownership or token issuer policy.

## Resolution references

- `res3-04` (P3) — fixed OIDC discovery transport and metadata identity.
