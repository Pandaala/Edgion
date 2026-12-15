---
name: forwarded-origin-defaults
description: Review upstream origin headers, route edits and attempt-local IP publication.
knowledge_type: regression-guards
---

# Forwarded origin defaults

## Conclusion and scope

After HTTP or gRPC route matching, `pg_request_filter::initialize_forwarded_headers`
initializes Proto, Host and Port once. By default use downstream TLS
(listener type when the digest is absent), the validated entry authority and
its valid explicit port or the listener port. Keep IPv6 brackets and explicit
ports. The normalized routing hostname loses this information.

For TLS termination ahead of Edgion, EGC `forwardedHeaders.trustedIpRefs`
authorizes the physical direct peer independently of global and plugin RealIp.
The two EGC fields may point at identical lists but have separate proof ordinals
and compilation. Check every reference against one current ConfigData view before
matching any. A missing, revoked or unmatched list set restores the defaults.
Keep a trusted origin only for single http/https, DNS or IP authority, and
canonical nonzero decimal port fields with matching explicit ports. A repeated
or malformed field invalidates the tuple. A proxy must replace client input.

Remove all incoming Forwarded and X-Forwarded-Prefix fields at initialization,
including for authorized peers. No RFC 7239 interpretation or prefix restoration.
Global RealIp and route matching run earlier. Ordinary plugins see the cleaned
headers and can explicitly set their own values. HTTP/1 Connection nominations
can still remove these two edits during attempt sanitization. Never restore them.
Share `strict_header_authority` with ProxyRewrite for the 63-byte DNS label bound.

## Rationale and evidence

Previously the upstream request clone could contain arbitrary client values
or none. `pg_upstream_request_filter::finalize_forwarded_headers` publishes
only XFF and RemoteIp. Keep that boundary so ordinary request filters can
replace or remove the defaults, and attempts cannot undo their edits. Shared
`validate_remote_ip_header_name` reserves all five names against a late IP
write. See [current plugin authority](plugin-request-authority.md).

Pingora 9eb88ed sanitizes each attempt before the upstream hook. Its
`ConnectionNominations` protects Host and Proto forwarding fields but could
strip the forwarded port. Reject that downstream nomination via
`end_response_400` (HTTP 400 or gRPC status 3).
Do not restore a header after hop-by-hop removal. Revisit if the fork protects
the port itself.

## Limits and verification

These mutable upstream headers do not authenticate a hostname or change
transport TLS, routing authority or OIDC redirect semantics. Review separately
if an earlier filter can rewrite these fields or a new consumer treats them as identity.

The Gateway `forwarded_origin` tests cover duplicate input, H2 authority,
port selection and route edits across attempts. `Gateway/RealIp` checks the
backend echo. Re-evaluate on changes to early filters, transport authority
validation, header publication order or proxy trust.

Historical gw-core3-04 verification passed for 75 Gateway request-filter tests and the Resources
reserved-name test. Both Gateway/RealIP cases passed using the repository
launcher and test client directly. The full integration runner stopped at
the macOS loopback alias preflight. The wire check used HTTP/1. H2 and TLS
selection were exercised with constructed request headers.

For trusted-forwarded-origin, seven Gateway tests matching `forwarded_origin`
and 25 Resources ProxyRewrite tests passed. The local Gateway/RealIP cases
and EgcRuntimeHotReload dynamic scenario passed with HTTP/1.1 and HTTP/2
origin probes, list replacement, deletion, recovery and route edits. The
probes simulated TLS offload by sending HTTPS metadata over plaintext.
The separate no-SNI TLS relay phase was capability-deferred.

## Resolution references

- gw-core3-04 — corrected missing or client-supplied X-Forwarded-Proto,
  X-Forwarded-Host and X-Forwarded-Port defaults.
- trusted-forwarded-origin — isolated direct-peer authorization, atomic origin
  fallback and removal of alternate ingress headers. See `forwarded_origin`
  and `Gateway/EgcRuntimeHotReload` for live list changes and route edits.
