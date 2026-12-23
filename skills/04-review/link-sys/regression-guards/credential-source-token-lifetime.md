---
name: credential-source-token-lifetime
description: Review OAuth2 Client Credentials response lifetimes and LinkSys provider defaults.
knowledge_type: regression-guards
---

# OAuth2 response lifetimes and explicit defaults

## Conclusion and scope

The Controller accepts an OAuth2 `expires_in` JSON integer or ASCII decimal
digit string from 40 to 604800 seconds. Only omission permits the current
LinkSys `spec.config.provider.defaultTokenLifetime` to supply the lifetime.
No configured value means acquisition fails on omission. An explicit invalid
value, including null, never selects the default. Both publication modes use
the same validated duration.

## Rationale and evidence

[RFC 6749 section 5.1](https://datatracker.ietf.org/doc/html/rfc6749#section-5.1)
allows omission and describes how the issuer can communicate a default.
Digit strings are an interoperability extension. The former required `u64`
rejected both cases during deserialization, preventing initial publication.

- `edgion-resources/src/resources/link_sys/credential_source.rs` validates the
  optional GEP-2257 configuration in whole seconds. The LinkSys CRD preserves
  sibling provider fields and supplies no default.
- `edgion-controller/src/services/credential_manager/providers/oauth2.rs`
  captures the setting from the prepared source. `parse_success_response`
  requires a JSON object before typed decoding because Serde also accepts
  positional arrays for structs. Only an absent field defaults. The provider
  checks the selected duration and Bearer material before publication.
- `service.rs` and `scheduler.rs` retain the 30-second margin, minimum remaining
  usability check and refresh scheduling. Exactly 40 seconds passes parsing
  but any positive request time leaves less than the 10 seconds required for
  publication after the margin. A malformed response remains an
  internal permanent failure with rotation-based retry. A fresh source with
  consumers and no published token reports Unavailable after such a failure.

## Alternatives and limits

The rotation interval is a scheduling limit and cannot establish issuer
validity. An operator value longer than the actual lifetime can cause upstream
rejection. Failed refresh does not extend the previous deadline. See the
[publication guard](credential-source-single-active-memory.md) for retention.
The Gateway's OpenID Connect plugin and bootstrap fallback are separate paths.

## Verification and re-evaluation

All 9 credential-source resource tests, 34 CRD coverage tests, 8 plugin
condition tests and 5 plugin type tests passed. These include configuration
bounds, serialization and provider field preservation.
All 123 targeted Controller tests passed across the credential manager,
LinkSys handler and CredentialInjector resolver. Provider tests cover explicit
precedence, omitted fields with and without a configured lifetime, positional
arrays, malformed values, duplicate fields and overflow.
The Kubernetes `CredentialSourceOAuth2Memory` scenario checks recovery after a
provider update. Script syntax and fixture ownership passed locally. No live
cluster run is claimed. Revisit if the supported issuer formats, lifetime authority,
publication deadlines or refresh policy change.

## Resolution references

- `ctrl3-04` (P3) addressed by typed response parsing and an opt-in lifetime.
  See the [operator contract](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/credential-injector.md#credential-lifecycle).
