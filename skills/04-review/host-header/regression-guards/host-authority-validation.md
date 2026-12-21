---
name: host-authority-validation
description: Review bracketed Host syntax for static upstream overrides and request-derived OIDC redirects.
knowledge_type: regression-guards
---

# Shared Host authority validation

## Conclusion and scope

`edgion-resources/src/common/host_authority.rs` owns the shared check.
An explicit port uses ASCII digits in the range 1–65535. Reject userinfo.
Brackets must enclose the entire host component and contain one IPv6 address
accepted by Rust's `Ipv6Addr`, including IPv4-mapped IPv6. Edgion excludes zone
identifiers and does not implement the IPvFuture form defined in
[RFC 3986 section 3.2.2](https://www.rfc-editor.org/rfc/rfc3986#section-3.2.2).

## Rationale and evidence

`http::uri::Authority` accepts `[invalid]`, `[]` and `a[b]`, with or without ports.
Checking only a nonempty host and the port let these values reach two static
overrides. Validate brackets in `parse_host_authority` before the portless return.
Both Controller validation and Gateway compilation use this decision for
[ProxyRewrite.host](../../plugin-runtime/regression-guards/proxy-rewrite-static-validation.md)
and [DynamicExternalUpstream.domainMap targets' overrideHost](../../tls/regression-guards/dynamic-external-upstream-sni-host-validation.md).
Diagnostics identify the field without echoing the value.

For [OIDC path redirects](../../oidc/regression-guards/redirect-uri-ignores-untrusted-forwarded-host.md),
`request_host` checks the live authority. An invalid value yields
`MissingRedirectHost` for login and omits `post_logout_redirect_uri` from the
identity provider logout URL. Absolute targets bypass this expansion.

## Alternatives and limits

Preserve registered names such as `api,west.example` on the general path.
`strict_header_authority` reuses the IPv6 result and keeps its additional DNS
and length checks for `hostFromHeader`, CSRF and trusted forwarded origins.
These consumers do not define listener admission or every possible Host edit.

## Verification and re-evaluation

`brackets_must_enclose_one_complete_ipv6_address` failed on `[invalid]` before
the fix. All 58 selected resource tests passed after the change, including
the shared parser, ProxyRewrite, DynamicExternalUpstream and CSRF tests.
Gateway tests passed for Controller and Gateway validation parity, login and
logout with invalid Host values, absolute redirects and HTTP/2 registered names.
The local ProxyRewrite integration suite and `ProxyRewriteHostDynamic` passed.
The `invalid-brackets` phase checks `Accepted=False` and HTTP 500 for
`[invalid]:443`, then restores a valid configuration and verifies the upstream
Host echo. OIDC coverage uses plugin sessions, without testing listener admission.

Recheck when the HTTP dependency, supported address forms or redirect authority
source changes.

## Resolution references

- `res-host-01` fixed in the shared parser.
