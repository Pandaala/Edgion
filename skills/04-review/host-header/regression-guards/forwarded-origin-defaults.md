---
name: forwarded-origin-defaults
description: Review upstream origin headers, route edits and attempt-local IP publication.
knowledge_type: regression-guards
---

# Forwarded origin defaults

## Conclusion and scope

After HTTP or gRPC route matching, `pg_request_filter::initialize_forwarded_headers`
replaces every incoming Proto, Host and Port value once. Use downstream TLS
(listener type when the digest is absent), the validated entry authority and
its valid explicit port or the listener port. Keep IPv6 brackets and explicit
ports. The normalized routing hostname loses this information.

## Rationale and evidence

Previously the upstream request clone could contain arbitrary client values
or none. `pg_upstream_request_filter::finalize_forwarded_headers` publishes
only XFF and RemoteIp. Keep that boundary so ordinary request filters can
replace or remove the defaults, and attempts cannot undo their edits. Shared
`validate_remote_ip_header_name` reserves the three names against a late IP
write. See [current plugin authority](plugin-request-authority.md).

Pingora 9eb88ed sanitizes each attempt before the upstream hook. Its
`ConnectionNominations` protects Host and Proto forwarding fields but could
strip the forwarded port. Reject that downstream nomination via
`end_response_400` (HTTP 400 or gRPC status 3).
Do not restore a header after hop-by-hop removal. Revisit if the fork protects
the port itself.

## Limits and verification

These values are mutable after matching. They do not authenticate a hostname
or recover an external TLS hop. See the [trusted origin and remaining fields
task](../../../../tasks/todo/trusted-forwarded-origin.md) for deferred behavior.

The Gateway `forwarded_origin` tests cover duplicate input, H2 authority,
port selection and route edits across attempts. `Gateway/RealIp` checks the
backend echo. Re-evaluate on changes to early filters, transport authority
validation, header publication order or proxy trust.

Verification passed for 75 Gateway request-filter tests and the Resources
reserved-name test. Both Gateway/RealIP cases passed using the repository
launcher and test client directly. The full integration runner stopped at
the macOS loopback alias preflight. The wire check used HTTP/1. H2 and TLS
selection were exercised with constructed request headers.

## Resolution references

- gw-core3-04 — corrected missing or client-supplied X-Forwarded-Proto,
  X-Forwarded-Host and X-Forwarded-Port defaults.
