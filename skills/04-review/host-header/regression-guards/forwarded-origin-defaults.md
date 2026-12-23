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

Compatible HTTP service declarations can share one socket across classes
when their EGC targets agree. Startup retains one physical EGC handle.
Before this admission rule, reading trust from that handle could authorize
another Gateway's origin or discard a trusted origin. Compile the predicate in the class publication and borrow it from the
matched `owner.scope` after HTTP or gRPC selection. A class without
`parametersRef` has no origin trust. An unavailable scope still denies admission.
Retain the captured policy across retries and use one live IpList snapshot at
initialization. Global RealIp and XFF limits remain listener-scoped. See
[EGC consumer scope](../../../01-architecture/02-gateway/egc-consumer-scope.md).
Recheck if listener ownership, scope reuse or early route selection changes.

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

### Shared listener isolation

For follow-up 01, 155 targeted Gateway tests passed, including
`forwarded_origin_follows_the_captured_gateway_in_both_owner_orders` for
publication order, absent parametersRef, shared EGC, retained snapshots and
separate sockets. Before the shared EGC target check, local `PluginPolicyDynamic`
passed with both physical binding orders confirmed in startup logs on port 58340. Each run checked
both hosts' backend Proto, Host and Port over HTTP/1.1 and h2c while changing
one class at a time. `EgcRuntimeHotReload` passed with live list updates,
RealIp, XFF and route edits. TLSRoute termination phases were capability-deferred.
These checks did not exercise a live Kubernetes cluster.

The current scenario checks independent EGC trust updates on ports 58330
and 58332. Port 58340 now verifies that only one incompatible owner can
serve and that the rejected hostname cannot reach its backend.

### Accepted risk during EGC updates

The fallback above applies to the active configuration. For trusted-forwarded-origin
follow-up 02 (`forwarded-origin-invalid-binding-metadata`), the maintainer accepted
the residual risk without a code change on 2026-12-15. Triggering it requires an
EGC writer to remove `trustedIpRefs` while supplying malformed internal binding
metadata. An HTTP client alone cannot trigger this configuration error.

The EGC CRD preserves unknown fields under `spec.forwardedHeaders`. If Kubernetes
admits the update, a type error in `invalidInput` or `resolvedRefs` can fail
`origin_trust::Wire` decoding before the handler recomputes authority.
The typed watch error path in Kubernetes `resource_controller.rs` retains the
committed snapshot. The previous peer may therefore still supply Proto, Host
and Port. Static review confirmed the decode and error paths. Admission,
recovery timing and backend headers were not verified in a live cluster.

The decision avoids special decoding for schema-hidden fields that operators
rarely supply. Reconsider invalidating only origin trust if tooling starts
copying binding metadata into manifests, stale trust is observed, or the
schema or watch recovery behavior changes.

### Request handling and historical verification

The [CSRF origin policy](../../csrf/regression-guards/request-origin-policy.md)
captures the target immediately after initialization, before ordinary forwarding edits.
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
