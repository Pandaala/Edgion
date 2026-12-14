---
name: chain-verification-header-mode
description: Decision rule for HeaderCertAuth Header-mode certificate chain verification findings. Read this file first when reviewing "Header mode only does single-layer CA matching, does not build full certificate chain" findings.
knowledge_type: review-evidence
---

# HeaderCertAuth Header Mode — Single-Layer CA Matching NOT-AN-ISSUE

## Conclusion

The `verify_leaf_der()` of `header_cert_auth` Header mode performs only single-layer CA matching (leaf-cert signature vs configured CA), without building a full X.509 path; classified as **NOT-AN-ISSUE**. Fix suggestions of the form "switch to webpki / implement chain-path construction" are not accepted.

## Core Rationale

**1. Architectural premise of Header mode**

Header mode's prerequisite is a TLS-terminating proxy in front (Nginx / Envoy / Traefik / HAProxy):
- The proxy has already performed full X.509 chain verification (root → intermediate → leaf) at the TLS handshake layer
- After verification passes, the cert is placed into a header (such as `ssl-client-cert` / `x-forwarded-client-cert`)
- The cert that Edgion reads from the header is already a cert trusted via the proxy

In this architecture, `verify_leaf_der()` is **secondary filtering** ("which CA organization that I configured does this cert belong to"), not first-time security verification. Single-layer matching satisfies this purpose.

**2. Deployment and executable trust checks**

The historical deployment-only conclusion was too broad. gw-plugin-02
demonstrated that the direct signature check could accept a publicly available
leaf without proof that its presenter possessed the private key. The
[proxy trust and forwarding guard](../regression-guards/certificate-identity-header-projection.md)
requires a trusted physical peer even when the default mode is implicit.
Operators still own ingress isolation, original mTLS verification and removal
of all client-supplied assertions at the terminator. Revisit this evidence if
the TLS terminator contract or issuer matching model changes.

## Fix Suggestions Not Accepted

- Introduce `webpki` for path construction (rustls ecosystem; incompatible with the BoringSSL project, and redundant)
- Implement chain traversal manually with `x509_parser` (already verified by the proxy; redundant here; many implementation details, risk of new bugs)
- Require all configured CAs to be cross-validated (breaks the current flat CA bundle usage)

## Connection mode

Connection mode bypasses Header verification. Strict frontend mTLS verifies
the client chain at handshake. Gateway AllowInsecureFallback also exposes
presented metadata but accepts verification failures. Identity-only consumers
retain that existing behavior and must use strict verification for trusted
identity. SanitizeSet requires an exposed verified leaf. SslCtx excludes
InsecureFallback even if a client presented a certificate.

## Actual CA reference boundary

The chain-verification rationale does not authorize detached carried CA material.
`BoundPluginEntry::header_cert_auth` binds the actual active Header configuration;
its compressed material selection matches each Secret to a valid declared target
through the canonical TLS metadata/provenance checker. Missing/invalid siblings
do not poison later valid CAs. Material namespace is explicit and exact; omitted
owner/reference namespace still follows canonical defaulting. Connection mode is
inert with respect to CA fields. The Gateway constructor consumes this loan and
has no HeaderCertAuth global Secret-store fallback.

Runtime preflight precedes entry-cache access. Rejected or absent carried material
rebuilds the existing partial/empty pool; invalid active source fails construction.
The cache belongs to one immutable PluginGeneration, so valid source replacement
uses a fresh cache. Proxy trust is evaluated separately from the CA material binding.
The existing direct signature, certificate validity, anonymous and error behavior
remain independent. Identity/crypto/cache unit controls are scoped evidence, not
live TLS deployment or Gateway API conformance evidence.
