---
name: ordinary-response-cache-variation
description: Review Origin variation, wildcard credentials and shared HTTP caching for both Gateway CORS filters.
knowledge_type: regression-guards
---

# Ordinary CORS responses vary by Origin

## Conclusion and scope

Each executing CORS filter appends `Vary: Origin` once on ordinary responses,
including those for missing or denied origins. Only allowed origins receive
gateway-generated allow headers. Preserve upstream Vary fields and independent
append operations. Do not deduplicate the generic pending-header queue.

Native `GapiCorsFilter::run_upstream_response_filter` rechecks the live Origin.
For an allowed origin, `allowOrigins: ["*"]` with `allowCredentials` false or
omitted returns `*` regardless of Cookie or Authorization. Other allowed cases
echo the origin. Native wildcard matching still includes textual `null`.

EdgionPlugins `Cors::run_request` queues the append at request time, before
`run_response_header_sync_tail` applies pending operations. Even `allowOrigins: "*"`
omits allow headers for missing and `null` origins. Timing-Allow-Origin can
also vary between two allowed origins. The extension's `**` still echoes the
allowed origin.

## Rationale and evidence

Both paths previously skipped the append on early returns. With a cacheable
GET, warming a shared cache with no Origin or a denied origin could then
prevent an allowed client from receiving Access-Control-Allow-Origin. The
extension's `*` also skipped the append on success, allowing a cached wildcard
to reach a denied `null` request. See [Fetch and HTTP caches](https://fetch.spec.whatwg.org/#cors-protocol-and-http-caches)
and [RFC 9111 section 4.1](https://www.rfc-editor.org/rfc/rfc9111.html#section-4.1).

Native wildcard selection also used to switch between `*` and an echoed origin
for the same Origin based on credential headers. [Gateway API v1.6.2](https://github.com/kubernetes-sigs/gateway-api/blob/v1.6.2/apis/v1/httproute_types.go#L1427-L1435)
allows a stable wildcard when credentials are disabled. This avoids varying
by full Cookie and Authorization values for CORS. Applications remain
responsible for protecting personalized responses from shared caches.

## Alternatives and limits

Origin variation costs cache entries. The fixed-header exception in Fetch
does not apply when missing or rejected origins receive different headers.
This covers filters that execute and caches that honor Vary. It does not
invalidate old entries or govern later response-header overrides.
With Edgion ResponseCache `sharePublicGet`, include Origin in the declared
`vary` set. The existing `RequestState::permitted_vary` gate rejects
undeclared dimensions when sealing the response.

[OPTIONS responses are not HTTP-cacheable](https://www.rfc-editor.org/rfc/rfc9110.html#section-9.3.7).
Keep [preflight ownership](preflight-route-cors-single-owner.md), native
preflight credential checks and the extension's `should_add_vary_header`
gate for local and forwarded preflights. Denied preflights still terminate
locally with an empty 204.

## Verification and re-evaluation

The pre-fix shared-topology probe put NGINX 1.27.5 in front of the Gateway
with `proxy_cache_key "$host$request_uri"` and default Vary handling. Route
GET `/cache?variant=finite` and `/cache?variant=vary` to the integration
test server with `X-Response-Cache-Fixture: response-cache-static`. Both
return `public, max-age=60`. Only the latter adds `Vary: x-cache-vary`.
Use a fresh host per sequence, compare against direct Gateway responses,
and record `$upstream_cache_status` for the first, second and repeated second
requests. Both allowlists produced MISS/HIT/HIT for absent or denied then
allowed, versus MISS/MISS/HIT in reverse. Extension wildcard allowed then
`null` produced MISS/HIT/HIT with a stale wildcard in both upstream cases.

After the fix, all 106 three-request sequences matched direct Gateway CORS
and timing headers. All 98 cross-origin or missing-origin transitions gave
MISS/MISS/HIT. Eight same-origin native wildcard sequences switching Cookie
or Authorization gave MISS/HIT/HIT with a stable `*`. Both upstream cases
retained their original Vary tokens and added Origin. This covered explicit
lists, wildcard, credentials, textual null, extension timing and `**`.
Direct OPTIONS checks preserved the existing 204 policies. The shared-topology
`test_native_cors_expose_headers.py` also passed all seven phases. This was
an HTTP-header and cache check without a browser.

Recheck the direct and cached headers if dispatch, Origin matching, timing
policy, wildcard selection or pending response operations change.

## Resolution references

- `gw-plugin-05` follow-up `cors-origin-cache-variation` (P2 bugfix).
