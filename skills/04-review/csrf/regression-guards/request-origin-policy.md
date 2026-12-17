---
name: csrf-request-origin-policy
description: Review optional CSRF origin checks, proxy trust, metadata conflicts and token enforcement.
knowledge_type: regression-guards
---

# CSRF request origin policy

## Conclusion and scope

The [operator contract](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/csrf.md)
keeps token verification mandatory for every unsafe method at CSRF execution.
Absent originPolicy preserves token-only behavior. An empty policy requires
same-origin evidence. An unauthorized origin must stop before backend dispatch
with a fixed 403 even with a valid token. Allowed sources still need a valid
token pair. Token failures retain 401.

## Rationale and evidence

The signature covers time and nonce. Cookie control alone cannot satisfy the
header requirement. Previously the plugin could not independently reject a
valid pair from an unauthorized origin. No independent browser bypass was proven.

The listener publication derives capture demand from selected CSRF configurations.
The early hook reads the original Origin (Referer only if absent) and Sec-Fetch-Site
before request ID and ordinary plugin edits. The request filter pins the target
immediately after [forwarded origin initialization](../../host-header/regression-guards/forwarded-origin-defaults.md)
under the selected GatewayClass. The listener flag grants no proxy trust.
CsrfOrigin normalizes scheme, host and effective port for target and exact exceptions.
OriginPolicy rejects invalid or contradictory evidence even with allowMissingOrigin.
A sibling or cross-site signal alone cannot identify an allowed origin.

## Alternatives and limits

The policy does not authorize CORS, bind tokens to a session or authenticate
non-browser clients. Preserve the [method rewrite boundary](execution-time-method-rewrite-boundary.md).
Scope-wide capture can include other routes on the listener. No request body,
token or Referer path is retained by origin evidence.

## Verification and re-evaluation

Recheck shared listeners, retained plugin generations, early hook ordering,
authority normalization and dynamic policy replacement when these paths change.
The CSRF unit cases distinguish absent, invalid and conflicting sources.
The method boundary fixture counts backend effects. CsrfSecretRotation toggles
the policy before rotating the signing key.

Local verification passed 10 resource CSRF tests, 25 Gateway tests filtered
by `csrf`, 39 CRD checks and the targeted `EdgionPlugins/Csrf` integration
run including `Dyn_CsrfSecretRotation`. The targeted fixture uses only the
primary IPv4 loopback. No Kubernetes or browser run was performed.

## Resolution references

- gw-plugin-07 (origin checks), csrf-request-origin-policy. Optional defense in depth.
