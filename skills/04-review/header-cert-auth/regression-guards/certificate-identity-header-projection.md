---
name: certificate-identity-header-projection
description: Use when reviewing HeaderCertAuth SAN/DN projection, missing certificate fields, anonymous continuation, or identity header mutation failures.
knowledge_type: regression-guards
---

# Certificate identity destinations exclude untrusted input

## Proxy trust and certificate forwarding (gw-plugin-02)

A valid public leaf could previously establish identity without authenticating
its presenter. HeaderCertAuthConfig now requires trustedIpRefs for explicit or
default Header mode. PreparedConditionReferences clears imported resolutions,
binds the enabled request field as Trust and reuses Controller grants and
IpConditionCompiler. HeaderCertAuth::authenticate uses direct_peer_ip before
decoding. All lists must be readable in one dispatch snapshot and one must
match. RemoteIp, XFF and PROXY assertions cannot substitute for the socket
peer. A trusted proxy still has to authenticate clients and replace external
assertions. Keep [direct issuer filtering](../review-evidence/chain-verification-header-mode.md)
and the [single-leaf boundary](base64-leaf-der-ownership.md).

Sanitize removes every configured input occurrence in either mode. ForwardOnly
preserves a single verified Header value. SanitizeSet uses the exposed verified
Connection leaf, with a redacted native reference in the handshake digest and
on-demand encoding. The handshake reuses the otherName DER length to withhold
leaves over 16 KiB before any per-request encoding, preserving metadata.
Anonymous continuation always removes the credential.
The plugin seals the resulting value or absence in sparse request state.
pg_upstream_request_filter rejects changes before each main upstream attempt.
[Post-filter mirror dispatch](../../request-mirror/regression-guards/request-mirror-committed-body-snapshot.md)
excludes sealed names even when RequestMirror precedes HeaderCertAuth.
The HTTP client can still supply defaults such as `Accept: */*`.
Reserve X-Forwarded-For, X-Edgion-Region-Hop, X-Mirror, traceparent, tracestate, X-Trace-Id and grpc-timeout for
their later writers, including for identity outputs. An enabled HeaderCertAuth
in either generation under the current GatewayClass policy blocks
[DSL/WAF runtime retention](../../plugin-runtime/intentional-design/edgionplugins-key-scoped-last-known-good.md)
so a revoked read grant cannot survive an invalid program update.

## Backend client identity

The gw-plugin-02 follow-up `header-cert-auth-backend-mtls` implements a
Gateway-side credential requirement. In either mode, executing an entry with
`requireBackendMtls: true` latches the requirement in request plugin state,
including anonymous continuation. The default is false. Controller validation
cannot predict which peer will serve a request. Preserve the existing
[policy and identity precedence](../../tls/regression-guards/backend-client-identity-tls-selection.md).

`pg_upstream_peer::enforce_backend_mtls` checks the final peer after authority
composition on every attempt, before dialing or pooling. Reject plaintext,
missing client credentials, disabled chain verification, missing identity verification
and empty SNI locally with 502. Identity requires hostname verification or the
[mandatory backend SAN check](../../tls/regression-guards/backend-server-identity.md).
Pingora's BoringSSL connector disables verification
for empty SNI. The server must request and verify the certificate. Neither a
configured key nor a successful handshake proves remote acceptance, including
on resumed sessions (RFC 8446 Appendix E.1.2). Ingress trust remains independent.

The [separate mirror client](../../request-mirror/intentional-design/mirror-uses-separate-http-client-bypasses-lb-tls-policy.md)
does not inherit the primary peer's TLS identity. Before arming a writer, inspect the captured global,
Gateway, ancestor, leaf and candidate backend runtimes. Skip mirrors even
for a conditional requirement or an unselected backend. Only actual plugin
execution constrains the primary peer. Re-evaluate on changes to dispatch,
runtime publication, TLS connector verification, pooling or peer selection.

Verification on 2026-12-14 passed 11 resource, 2 Controller, 74 Gateway
and 9 request-state tests, 39 CRD checks and all nine quick checks.
Local `TLS/BackendTLS` counters confirmed zero protected HTTP deliveries
for plaintext, server-only and missing-identity selections, suppressed
mirrors in three orders, and successful mTLS retry and keepalive.
`HeaderCertHeadersDynamic` verified enable/disable on live traffic.
Both runs reused freshly built binaries and checked only the required
127.0.0.1 loopback address on macOS. The shared counter needs one local
server process. Kubernetes and TLS session resumption were not tested.

## Identity projection and scope

Executing HeaderCertAuth instances clear their active output names before publishing identity:
`upstreamHeaders.dnHeader`, `sanHeader`, and `fingerprintHeader` with `skipConsumerLookup: true`;
otherwise `consumerHeader` and `fingerprintHeader`. Cleanup removes all input field lines,
including on anonymous continuations. An absent SAN or a certificate value that is not valid
HTTP header text (`HeaderValue::from_str`; since 2026-11-09, formerly only CR/LF/NUL) must not
preserve a client-supplied value: in consumer mode it is an invalid identity
(`allowAnonymous` continuation when allowed), in `skipConsumerLookup` mode the DN/SAN field is
skipped, and the fingerprint is skipped. Certificate bytes therefore never reach the write as a
mutation error. Distinct output names express distinct certificate fields.

Removal and write errors (only configuration-driven now: invalid or gRPC-transcoder-sealed
names) deny through the plugin's `reject` path — the configured `errorStatus`, the shared
failure delay, push_err `certificate header mutation failed`, and
`EdgionErrorCode::AuthHeaderMutationRejected` — including anonymous identity writes and
source-credential removal (since 2026-11-09; formerly a fixed undelayed 500, changed by user
decision so the response matches an authentication failure and does not reveal a valid
certificate by status or timing). They cannot enter `allowAnonymous` fallback.
Before awaiting denial, `header_failure` protects the configured certificate
name even if removal failed. A new seal requires absence and an existing seal
stays intact. See the [direct access log projection guard](../../observability/regression-guards/certificate-header-log-projection.md).
Authentication/identity errors retain the existing authentication-failure policy. Static
PluginLog errors carry no certificate, header name/value, or underlying adapter detail.

## Rationale and evidence

ISSUE-003 reported a trusted CN-only client authenticating in Connection mode while sending
a forged custom SAN destination. The old `apply_headers` skipped `sans.first() == None`,
returned success, and left that input available to upstream authorization.
TLS whitelist validation does not require SANs unless a SAN allowlist is configured.
Handshake metadata extraction and HTTP `capture_tls_metadata` therefore legitimately carry
an empty `ClientCertInfo.sans` into the plugin.

The correction belongs to `edgion-gateway/src/plugins/http/header_cert_auth/plugin.rs`.
The plugin authenticates before clearing the credential. It clears all active names before any write to
avoid erasing earlier trusted writes when destinations alias. `HeaderApplicationError`
separates identity selection failure from mutation failure, preventing anonymous fail-open.
The original ISSUE-003 change did not modify the schema.

## Alternatives and limits

The [per-plugin ownership decision](../../security/intentional-design/auth-identity-headers-overwrite-written-names.md)
does not accept untrusted values on active certificate outputs. This fix does not reserve
a global identity-header family or sanitize disabled/condition-skipped plugin paths.
Inactive DN/SAN names in consumer mode and the consumer name on successful direct projection
remain unowned. Later plugins retain ordinary execution-order mutation semantics.

Output aliases retain existing last-write behavior: DN, SAN, fingerprint; or consumer,
fingerprint. Anonymous marker/consumer writes can also alias configured destinations.
Such aliases carry the final trusted write, not necessarily a value of the destination's
nominal certificate field. The configured certificate name must differ from active outputs and the anonymous marker.

Envoy's analogous XFCC `SANITIZE_SET` reconstructs the complete header from the current
certificate, so missing SAN fields never preserve the old input. Its explicit forwarding
modes have separate semantics; they do not justify accidental pass-through here.
See [Envoy XFCC implementation](https://github.com/envoyproxy/envoy/blob/main/source/common/http/conn_manager_utility.cc).

## Verification and re-evaluation

Verification for gw-plugin-02 on 2026-12-14:

- Focused tests passed in resources (11), Controller (2) and Gateway (70),
  including imported proof replacement after grant revocation, peer and list
  failures, both encodings, TLS policy evidence, sealing, mirrors and layout.
  Full and delta publication tests cover grant revocation with invalid DSL
  and WAF programs. Reserved-name checks and oversized leaf export also passed.
- The CRD coverage script passed 31 fixed-field and eight condition tests.
- The local HeaderCertAuth integration run passed all 19 report entries,
  including HeaderCertHeadersDynamic. The same leaf was accepted, denied,
  accepted and denied again across live list changes without rewriting the
  plugin. The suite also observed anonymous cleanup and actual TLS leaf
  replacement. Final local report: `tmp/integration_testing/testing_20261214_162338/report.log`.
- All nine project quick checks passed. Clippy reported existing warnings
  outside the modified lines.
- No live Kubernetes run. The separate suite inventory reported missing
  AuthClaimHeadersDynamic, DownstreamEcdhCurves, OidcSessionExpiry and
  metrics_lifetime outside this feature. HeaderCertHeadersDynamic is registered.

Historical verification for ISSUE-003:

- `cargo test --locked -p edgion-gateway --lib plugins::http::header_cert_auth`:
  26 passed. Real Pingora request headers cover duplicate/missing/unsafe output values,
  inactive destinations, anonymous continuation, sensitive values, and input/output aliases.
  Failure injection covers removal, certificate/anonymous writes, and source hiding.
- `cargo test --locked -p edgion-tests --lib header_cert_headers`: 2 passed,
  validating generated client trust/SAN differences and duplicate-header observation.
- `run_integration.sh --no-prepare -r EdgionPlugins -i HeaderCertAuth`: PASS with freshly
  built binaries. Existing Header-mode cases and `HeaderCertHeadersDynamic` passed, including
  real OptionalMutual handshakes, EdgionTls explicit certificate exposure, CN-only/SAN/anonymous
  upstream observations, and A-to-B-to-A destination reload. Final metrics, unknown-field,
  requeue and cache-residue gates passed. Local report:
  `tmp/integration_testing/testing_20261029_215501/report.log` (ephemeral verification artifact).
- K8s suite parity (73 dynamic scenarios), parity regression tests, and mocked dynamic-runner
  tests passed. The reset Gateway matches the existing shared mTLS Gateway; cleanup owns only
  this scenario's four resources. This is registration/restoration evidence, not a live K8s run.

- All nine project quick checks passed: `cargo fmt --all`, workspace all-target check
  and clippy, agent-doc validation, SSA force, metrics inventory, Pingora source policy,
  Gateway API transform contract, and unit-test layout. Clippy retained warnings at
  unrelated existing sites; no warning points to this correction. Full workspace tests
  were not run.

Re-evaluate when output selection, certificate exposure, anonymous behavior, session mutation
semantics, credential hiding, or plugin execution ordering changes. Header-mode verification
and Connection-mode TLS trust remain separate prerequisites.
Re-evaluate gw-plugin-02 if peer provenance, reference binding, TLS exposure, mirror ordering or final attempt preparation changes.

## Resolution references

- ISSUE-003 — configured HeaderCertAuth SAN destination retained forged input for a trusted
  client certificate without SAN; correction and verification tracked in this change.
