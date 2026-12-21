# JWE Decrypt Plugin

> **🔌 Edgion extension**
>
> JweDecrypt is a JWE decryption authentication plugin provided by the `EdgionPlugins` CRD, not part of the standard Gateway API.

## Overview

`JweDecrypt` decrypts Compact JWE tokens from request headers during the request phase (currently supporting `alg=dir` + `enc=A256GCM`), and passes the decrypted plaintext to the upstream service.

Use cases:
- Clients use JWE to transmit encrypted identity payloads
- The gateway performs unified decryption, so backends only consume plaintext or mapped identity headers
- Standard authentication failure responses similar to `KeyAuth` / `JwtAuth` are needed

## Features

- Reuses common authentication capabilities:
  - `send_auth_error_response()` for unified error responses
  - `set_claims_headers()` for payload field-to-header mapping (with injection protection and size limits)
- Supports strict mode (`strict`) and bypass mode
- Prepares one immutable AES-GCM cipher when each plugin runtime generation is constructed; a Secret update is resolved by the Controller and takes effect through publication of a replacement generation
- Requires the protected header to be a JSON object with unique member names and rejects `zip` or `crit`; unknown non-critical parameters remain accepted and are authenticated as part of the original protected-header AAD
- Supports `payloadToHeaders` dot-notation paths (e.g., `user.department`)
- Optional `authFailureDelayMs` slows sequential retries after authentication failures.
- Supports `base64Secret` for double-base64-encoded keys

## Quick Start

Create the decryption key Secret, then wire it to a plugin and an HTTPRoute:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: jwe-key-secret
  namespace: production
type: Opaque
data:
  secret: MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=  # base64 of a 32-byte key
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: jwe-decrypt-plugin
  namespace: production
spec:
  requestPlugins:
    - type: JweDecrypt
      config:
        secretRef:
          name: jwe-key-secret
        strict: true
---
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: api-route
  namespace: production
spec:
  parentRefs:
    - name: main-gateway
  rules:
    - matches:
        - path:
            type: PathPrefix
            value: /api/
      filters:
        - type: ExtensionRef
          extensionRef:
            group: edgion.io
            kind: EdgionPlugins
            name: jwe-decrypt-plugin
      backendRefs:
        - name: api-service
          port: 8080
```

> With only `secretRef` specified, all other fields use their defaults: reads the `authorization` header, writes the decrypted payload back to the same `authorization` header, strict mode enabled, no prefix stripping.

## Configuration Parameters

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `secretRef` | Object | **Required** | Reference to a K8s Secret containing a `secret` field |
| `keyManagementAlgorithm` | Enum | `Dir` | Key management algorithm (currently `Dir` only) |
| `contentEncryptionAlgorithm` | Enum | `A256GCM` | Content encryption algorithm (currently `A256GCM` only) |
| `header` | String | `authorization` | Request header to read the JWE token from |
| `forwardHeader` | String | `authorization` | Request header to write the decrypted plaintext to (upstream receives this) |
| `stripPrefix` | String | none | Prefix to strip before extracting the token (e.g., `Bearer `) |
| `strict` | Boolean | `true` | Reject the request when no token is present; set to `false` to allow anonymous pass-through |
| `hideCredentials` | Boolean | `false` | Remove the original credential header before proxying upstream |
| `base64Secret` | Boolean | `false` | Decode the Secret value as base64 one additional time (for double-encoded keys) |
| `maxTokenSize` | Integer | `8192` | Maximum token length in bytes |
| `allowedAlgorithms` | Array\<Enum\> | none | Content encryption algorithm allowlist; must include `contentEncryptionAlgorithm` if set |
| `payloadToHeaders` | Object | none | Map decrypted JSON payload fields to upstream request headers (supports dot-path, e.g. `user.department`). Destination names are case-insensitive and must be unique within this plugin instance |
| `maxHeaderValueBytes` | Integer | `4096` | Maximum size per mapped header value |
| `maxTotalHeaderBytes` | Integer | `16384` | Maximum total size for all mapped headers |
| `storePayloadInCtx` | Boolean | `false` | Store the decrypted payload in the `jwe_payload` context variable (readable by downstream plugins; excluded from access log) |
| `authFailureDelayMs` | Integer | `0` | Extra wait before an authentication failure response, 0–5000 ms. Omit or set to `0` for no delay. Higher values are invalid. |

Payload-header destinations are canonicalized and ordered before request processing. Case variants such as `X-User` and `x-user` therefore conflict within one JweDecrypt plugin configuration and are rejected. Separate plugins retain execution-order, last-write-wins behavior.

### Configured projection headers

When this plugin executes, all configured projection destinations are removed before
bounded claim/payload projection. Missing, empty, unsupported, unsafe, or oversized
values leave their destination absent, including destinations after aggregate-budget
exhaustion. Removal or projection write failure is rejected like a decryption failure
(`401`, or `401 JWE token required` on the no-token path) after `authFailureDelayMs`, records
the diagnostic `AuthHeaderMutationRejected`, and does not forward the request.
This also applies to non-strict no-token allowance and non-JSON decrypted payloads. On the
non-strict no-token allowance `forwardHeader` is removed as well, so it never carries a
client-supplied value; a failure to write the decrypted payload to `forwardHeader` keeps its
separate `400 Invalid JWE format` response. With `hideCredentials`, a failure to remove the
token header is rejected like a decryption failure after `authFailureDelayMs` (access log
`credential removal failed`, diagnostic `AuthHeaderMutationRejected`) instead of forwarding the
token.
Unconfigured names are unaffected. Disabled or condition-skipped plugins do not run
cleanup; these paths provide no authenticated-header guarantee.

## Common Configuration Scenarios

### 1. Decrypt and forward to a different header

Use a dedicated `x-decrypted-auth` header for the upstream instead of overwriting `authorization`.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: jwe-decrypt-forward
  namespace: production
spec:
  requestPlugins:
    - type: JweDecrypt
      config:
        secretRef:
          name: jwe-key-secret
        header: authorization
        forwardHeader: x-decrypted-auth
        stripPrefix: "Bearer "
        hideCredentials: true
```

### 2. Map payload fields to upstream headers

Unpack specific fields from the decrypted JSON payload and inject them as individual upstream headers.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: jwe-decrypt-claims
  namespace: production
spec:
  requestPlugins:
    - type: JweDecrypt
      config:
        secretRef:
          name: jwe-key-secret
        stripPrefix: "Bearer "
        hideCredentials: true
        payloadToHeaders:
          uid: x-user-id
          user.department: x-user-dept
          permissions.admin: x-is-admin
        maxHeaderValueBytes: 4096
        maxTotalHeaderBytes: 16384
```

### 3. Lenient mode with an optional failure delay

Allow requests without a JWE token to pass through anonymously. When a supplied token fails authentication, wait an extra 200 ms to slow sequential retries.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: jwe-decrypt-lenient
  namespace: production
spec:
  requestPlugins:
    - type: JweDecrypt
      config:
        secretRef:
          name: jwe-key-secret
        strict: false
        authFailureDelayMs: 200
```

### 4. Store payload in context for downstream plugins

Keep the full decrypted payload available to downstream plugins (e.g., DSL or CtxSet) via the `jwe_payload` context variable, without exposing it in access logs.

```yaml
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: jwe-decrypt-ctx
  namespace: production
spec:
  requestPlugins:
    - type: JweDecrypt
      config:
        secretRef:
          name: jwe-key-secret
        storePayloadInCtx: true
        strict: true
```

## Key Preparation and Protected Headers

The Controller resolves the referenced Secret before publishing the plugin configuration. The Gateway consumes only that Controller-resolved credential while constructing the runtime plugin generation and prepares either one immutable cipher or a fail-closed unavailable state for that generation. The request path does not reload the Secret or fall back to a Gateway-local Secret. When the Secret changes, the normal Controller re-resolution and requeue flow publishes a replacement plugin generation; an already-held request continues to use its captured generation.

The current compact-JWE implementation does not support compression or critical extensions. Any protected Header Parameter named `zip` or `crit` is rejected based on its presence, regardless of its value. Other unknown parameters are accepted when they are not marked critical. The original encoded protected segment, not reserialized JSON, remains the authenticated AAD. These restrictions describe the currently supported profile and are not a claim of complete RFC 7516 coverage.

## Error Semantics

Operator-facing configuration errors are reported through `Accepted`. A referenced Secret that is missing, lacks `data.secret`, contains invalid inner Base64 for `base64Secret`, or does not decode to a 32-byte A256GCM key is reported through `ResolvedRefs`. Unusable credential material still constructs a fail-closed `JweDecrypt` runtime instead of sealing the resource as a generic invalid plugin. The replacement generation does not retain the previous key.

Missing credentials, unusable key material, and ciphertext authentication failures use the same generic HTTP `401` authentication response, Bearer challenge, and configured `authFailureDelayMs`. Encoding details, key lengths, and Secret identifiers are never returned to the client. A missing token with `strict=false` still bypasses the plugin; with `strict=true` it receives the generic 401 required-token response.

| Scenario | Status Code | Client Body | PluginLog |
|----------|------------|-------------|-----------|
| Missing JWE and `strict=true` | `401` | `401 JWE token required` | `no token` |
| Invalid JWE format, including a non-object or duplicate-member protected header, `zip`, or `crit` | `400` | `400 Invalid JWE format` | `invalid format` |
| JWE missing required headers (`alg`/`enc`) | `400` | `400 JWE missing required headers` | `missing header` |
| Referenced Secret/key unavailable or undecodable | `401` | `401 JWE decryption failed` | `err: key load fail` |
| Resolved key length does not match A256GCM | `401` | `401 JWE decryption failed` | `err: key len err` |
| Decryption failed | `401` | `401 JWE decryption failed` | `err: decrypt fail` |
| Unsupported or mismatched algorithm | `400` | `400 Unsupported encryption algorithm` | `bad alg` |
| Algorithm not in allowlist | `400` | `400 Algorithm not allowed` | `alg denied` |
| Token exceeds size limit | `400` | `400 JWE token too large` | `token too large` |

## Related Links

- [JWE Decrypt — HTTPRoute filter view](../http-route/filters/edgion-plugins/jwe-decrypt.md) - Using JweDecrypt within an HTTPRoute filter
- [JwtAuth Plugin](../http-route/filters/edgion-plugins/jwt-auth.md) - JWT token authentication
- [OpenID Connect Plugin](openid-connect.md) - OIDC/OAuth2 authentication
- [ForwardAuth Plugin](forward-auth.md) - External authentication plugin
- [CtxSet Plugin](ctx-setter.md) - Context variable plugin; can read `jwe_payload` set by `storePayloadInCtx`
