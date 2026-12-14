---
name: certificate-header-log-projection
description: Review direct AccessLogExtern header collection after HeaderCertAuth forwarding, anonymous cleanup or mutation denial.
knowledge_type: regression-guards
---

# Exclude certificate headers from direct access log collection

## Conclusion and scope

For each request, skip any `AccessLogExtern` declaration whose source is
`header` and whose source name matches a HeaderCertAuth seal. Compare names
case-insensitively before reading the value. Preserve other declarations,
including earlier tiers using the same output key, and upstream forwarding.
See [log safety](../../../03-coding/01-log-safety.md) and the
[access log contract](../../../03-coding/observability/00-access-log.md).

## Rationale and evidence

[HeaderCertAuth](../../header-cert-auth/regression-guards/certificate-identity-header-projection.md)
sets a sensitive request header for Connection/SanitizeSet or Header/ForwardOnly
and seals the resulting value in `PluginAuxState.certificate_headers`.
Anonymous continuation seals absence. Terminal `pg_logging::logging` calls
`access_log::collect` on the modified request. Previously, `log_ext::resolve_field`
read the value as text and `should_mask` classified only its source and name.
An explicit declaration for `Accept` could log the first 256 bytes even under
default replacement because that name is unmasked by default.

On mutation denial, an active gRPC transcoder can reject removal of an
identity destination before credential cleanup runs, or reject removal of
the credential itself. Either path can leave the original header in the
session without reaching the normal seal. `HeaderCertAuth::header_failure`
calls `protect_failed_certificate_header` before the failure delay or any
response I/O. It pins absence for a new name without copying untrusted
input. The first seal wins on conflicts. The request still terminates.

## Alternatives and limits

`EdgionHttpContext::certificate_header_owned` identifies the protected source
for this request. A fixed blocklist would also suppress ordinary uses of
`Accept` and miss arbitrary custom names. Masking alone preserves raw text in
wrap and off modes. The sensitive flag also covers unrelated identity outputs.
This guard covers sealed names only. It does not track copied values in
[ctx aliases](../intentional-design/ctx-provenance-unmasking-risk.md), response
headers or requests where the plugin never ran.

## Verification and re-evaluation

Before the fix, `forwarded_certificate_never_enters_access_log` detected a
certificate prefix in the serialized Connection / Accept / replace case.
The regression test exercises the Pingora adapter,
a generated leaf, both encodings, mixed-case declarations, ordinary and
anonymous requests, and serialized entries in all three modes. A test callback
supplies TLS metadata, so this test does not verify handshake trust policy.
After the fix, all 57 tests selected by `cargo test --locked -p edgion-gateway
--lib -- header_cert_auth observe::access_log::log_ext certificate_header_seals`
passed, including the reproduction.

The subsequent denial-path review found that identity cleanup could
short-circuit removal. Before the denial fix,
`rejected_certificate_cleanup_excludes_unremoved_input` detected an Accept
certificate prefix under replace when the identity destination was Content-Type.
The test uses a real Pingora adapter with an installed transcoding plan.
Its separate Content-Type credential case injects the header after plan
installation to exercise the removal guard. Production transcoding rewrites
Content-Type before installation, so that case is adapter-level coverage only.
After the denial fix, all 109 selected Gateway tests passed, including both
cleanup failures in all three modes, a sensitive non-certificate control,
cancellation during the rejection delay, repeated protection, preservation
of verified seals, mirror filtering, terminal logging and transcoder transport.
Recheck when seal lifetime, denial ordering, header selection or terminal
collection changes.

## Resolution references

- gw-plugin-02 follow-up 2 — direct certificate header projection in access log extensions.
