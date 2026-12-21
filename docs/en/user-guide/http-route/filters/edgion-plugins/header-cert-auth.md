# Header Cert Auth Plugin

> **🔌 Edgion extension**
> 
> HeaderCertAuth is a client certificate authentication plugin provided by the `EdgionPlugins` CRD, not part of the standard Gateway API.

## Overview

Header Cert Auth authenticates clients by verifying their certificates. Two source modes are supported:
- **Header mode** (`mode: Header`): Reads the client certificate from an HTTP header (for scenarios where a front proxy / load balancer terminates TLS and forwards the certificate)
- **Connection mode** (`mode: Connection`): Reuses the verified client certificate from the mTLS connection context (direct TLS connection)

## Quick Start

### Create CA Certificate Secret

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: client-ca-cert
type: Opaque
data:
  ca.crt: <base64-encoded-ca-certificate>
```

### Configure the Plugin

Replace the example address with the physical address of the TLS terminator that connects to the Gateway.

```yaml
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata:
  name: trusted-proxies
spec:
  visibility: Namespace
  data:
    type: IpList
    config:
      items:
        - name: edge
          cidrs: ["192.0.2.10/32"]
---
apiVersion: edgion.io/v1
kind: EdgionPlugins
metadata:
  name: cert-auth-plugin
spec:
  requestPlugins:
    - type: HeaderCertAuth
      config:
        mode: Header
        trustedIpRefs:
          - name: trusted-proxies
        certificateHeaderName: X-Client-Cert
        caSecretRefs:
          - name: client-ca-cert
```

---

## Configuration Reference

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `mode` | Enum | `Header` | Certificate source mode. Allowed values: `Header` / `Connection` |
| `certificateHeaderName` | String | `"X-Client-Cert"` | Header name containing the certificate |
| `certificateHeaderFormat` | Enum | `base64Encoded` | Certificate encoding. Allowed values: `base64Encoded` (base64 PEM body without delimiters) / `urlEncoded` (URL-encoded full PEM) |
| `trustedIpRefs` | Array | Required in Header mode | IpList references for trusted TLS terminators. Omit in Connection mode. |
| `forwardPolicy` | Enum | `Sanitize` | Certificate forwarding policy, described below |
| `requireBackendMtls` | Boolean | `false` | Require TLS and a loaded Gateway client certificate and private key for every selected backend connection |
| `caSecretRefs` | Array\<Object\> | **Required** in Header mode | CA Secret references used to verify the client certificate. All certs in the referenced Secrets are loaded as trust anchors; include intermediates if the leaf is signed by one. Connection mode does not require this. |
| `skipConsumerLookup` | Boolean | `false` | Skip consumer mapping and pass the cert DN/SAN through directly |
| `consumerBy` | Enum | `sanOrCn` | Consumer identity resolution. Allowed values: `sanOrCn` (first SAN, fall back to CN) / `cn` (CN only) / `fingerprint` (cert SHA-256 fingerprint) |
| `upstreamHeaders` | Object | see sub-table | Upstream header names for identity propagation |
| `allowAnonymous` | Boolean | `false` | Allow the request as anonymous when authentication fails |
| `errorStatus` | Integer | `401` | Status code on verification failure (must be 400–599) |
| `errorMessage` | String | `"TLS certificate failed verification"` | Error message on failure |
| `authFailureDelayMs` | Integer | `0` | Extra wait before an authentication failure response, 0–5000 ms. Omit or set to `0` for no delay. Higher values are invalid. |

### `upstreamHeaders` sub-fields

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `consumerHeader` | String | `"X-Consumer-Username"` | Header for the resolved consumer identity |
| `dnHeader` | String | `"X-Client-Cert-Dn"` | Header for the certificate subject DN |
| `sanHeader` | String | `"X-Client-Cert-San"` | Header for the first SAN value |
| `fingerprintHeader` | String | `"X-Client-Cert-Fingerprint"` | Header for the certificate SHA-256 fingerprint |

---

## Usage Scenarios

### Scenario 1: Header Mode (Front Proxy + Certificate Forwarding)

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Header
      trustedIpRefs:
        - name: trusted-proxies
      certificateHeaderName: X-Client-Cert
      certificateHeaderFormat: urlEncoded
      caSecretRefs:
        - name: client-ca-cert
      forwardPolicy: ForwardOnly
```

### Scenario 2: Connection (mTLS) Mode

Reuse the certificate already verified during the TLS handshake. No `caSecretRefs` needed.

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Connection
      forwardPolicy: SanitizeSet
      consumerBy: sanOrCn
```

### Scenario 3: Allow Anonymous Access

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Header
      trustedIpRefs:
        - name: trusted-proxies
      caSecretRefs:
        - name: client-ca-cert
      allowAnonymous: true
```

### Scenario 4: Require Gateway mTLS Credentials for Backend Connections

Configure a `BackendTLSPolicy` for the target Service and reference the Gateway's client certificate and private key through `Gateway.spec.tls.backend.clientCertificateRef`. Neither the certificate reference nor this option enables backend TLS by itself.

```yaml
requestPlugins:
  - type: HeaderCertAuth
    config:
      mode: Connection
      requireBackendMtls: true
```

This option works in both `Header` and `Connection` modes. Once the plugin runs, the Gateway checks the selected backend before opening or reusing a connection, including on retries and for requests allowed through anonymously. If the connection would use plaintext or lacks the Gateway's client certificate or private key, the Gateway rejects the request locally without sending it to the backend.

For ordinary HTTP requests, the Gateway returns HTTP 502. For native gRPC and gRPC-Web, it returns HTTP 200 with `grpc-status: 13` (`INTERNAL`). Check the gRPC status in the native gRPC trailers-only response or in the final trailer frame of the gRPC-Web response body.

**Configure the backend to require and verify the Gateway's client certificate.** The Gateway can check its own connection settings but cannot infer whether the backend accepted its identity.

`RequestMirror` uses a separate client. The Gateway skips mirroring in either plugin order if an enabled HeaderCertAuth entry requires backend mTLS anywhere in the global, Gateway, route, delegated route, or candidate backend plugin chains. This applies even if the entry's conditions do not match or the Gateway selects a different backend. The main request incurs the backend check only when that entry runs.

---

## Behavior Details

- **Header mode**: Reads the certificate from the configured header, validates against the CA certificates in `caSecretRefs`
- **Connection mode**: Obtains the verified client certificate directly from the mTLS handshake context
- **Consumer identity**: Extracts identity from the certificate SAN, CN, or fingerprint based on `consumerBy`, and writes it to `upstreamHeaders.consumerHeader` (default `X-Consumer-Username`)
- Anonymous requests always remove the certificate header. Remove the old `hideCredentials` field and add `trustedIpRefs` in Header mode when upgrading. Otherwise the configuration is invalid.

| Policy | Mode | Certificate header sent upstream |
|---|---|---|
| `Sanitize` (default) | Both | Remove all occurrences |
| `ForwardOnly` | Header | Preserve one verified certificate supplied by a trusted proxy |
| `SanitizeSet` | Connection | Replace all input with the verified TLS client leaf in the configured encoding |

Header mode checks the physical peer before decoding. XFF, RemoteIp and PROXY protocol assertions cannot establish trust. Every list must be authorized and available, and at least one must match. List updates apply to new requests. Exclude shared NATs and passthrough load balancers. The proxy must authenticate the client, strip every incoming copy even when authentication is absent or fails, and set a new value only after success.

Header mode accepts one field value and one leaf. The encoded header is limited to 64 KiB and DER to 16 KiB, subject to HTTP header limits. The same limits apply to Connection mode with `SanitizeSet`.

### Certificate identity header ownership

Each executing plugin clears its active output destinations before writing identity values:
`dnHeader`, `sanHeader`, and `fingerprintHeader` when `skipConsumerLookup: true`, or
`consumerHeader` and `fingerprintHeader` otherwise. This also removes duplicate input fields.
With distinct output names, a certificate without a SAN leaves the SAN destination absent; DN/SAN and fingerprint values that are
not valid HTTP header text (for example containing a control character) are omitted rather than
retaining client input; such a consumer identity is treated as invalid (anonymous continuation
when `allowAnonymous: true`). Anonymous continuations clear the same active
destinations before writing the anonymous consumer marker and identity.

Header removal or write failures (a configuration problem such as a header name the gateway
cannot write) are rejected like an authentication failure — the configured `errorStatus`
after `authFailureDelayMs` — without forwarding, even with `allowAnonymous: true`. The access
log records `certificate header mutation failed` and the diagnostic
`AuthHeaderMutationRejected`. Even if cleanup leaves the certificate header in
the request, `accessLogExtern` skips direct collection of that header in every
masking mode. Authentication failures still use the configured rejection or
anonymous policy. Disabled or condition-skipped plugins do not perform cleanup, and inactive
output names and unrelated headers are not reserved.

Keep the certificate name distinct from active identity outputs and the anonymous marker. The Gateway checks the certificate header before each upstream attempt and rejects conflicting later changes locally.

When `requireBackendMtls` is off and HeaderCertAuth runs, [RequestMirror](./request-mirror.md) omits the protected certificate header value in either plugin order. An authentication rejection prevents mirror delivery. The mirror client can still add its own defaults such as `Accept: */*`.

For Connection mode with EdgionTls, enable `edgion.io/expose-client-cert: "true"` on the
EdgionTls resource. Gateway mTLS configured through `spec.tls.frontend.default` or
`spec.tls.frontend.perPort` exposes certificate metadata automatically on the Gateway path.
Use strict verification for Gateway client authentication. `AllowInsecureFallback` can expose unverified identity metadata and cannot supply a verified leaf for `SanitizeSet`.

---

## Troubleshooting

- The Gateway reserves `X-Forwarded-For`, `X-Mirror`, `traceparent`, `tracestate`, `X-Trace-Id` and `grpc-timeout`. Choose other names for `certificateHeaderName` and all `upstreamHeaders` fields. Also avoid the configured `remoteIpHeader` and custom RequestId destinations.
- If HeaderCertAuth is enabled in either generation under the current GatewayClass policy, a DSL or WAF error that invalidates the update causes requests to fail closed. Fix the program to restore service. Reusing the old configuration could preserve revoked proxy access.

### Problem 1: Certificate Verification Fails

**Cause**: CA certificate mismatch or incomplete certificate chain.

**Solution**:
```bash
openssl verify -CAfile ca.crt client.crt
```

### Problem 2: Certificate Parsing Fails from Header

**Cause**: Certificate encoding format doesn't match `certificateHeaderFormat`.

**Solution**: Ensure the front proxy uses the same encoding format as configured.

---

## Security Best Practices

### ✅ Recommended

- Supply a trusted `caSecretRefs` bundle and keep verification on; include intermediate CAs when the leaf is signed by one.
- In Header mode, ensure only the trusted TLS terminator can set `certificateHeaderName`; strip that header from untrusted ingress so clients cannot spoof a certificate.
- Restrict access with `consumerBy` plus upstream authorization where the set of clients is known.
- Keep `forwardPolicy: Sanitize` (the default) unless the backend itself needs the certificate.
- Prefer Connection (mTLS) mode when the gateway terminates TLS directly — the certificate is verified during the handshake and cannot be header-spoofed.

### ❌ To avoid

- Trusting `certificateHeaderName` from sources other than your TLS terminator (header spoofing).
- Enabling `allowAnonymous: true` on routes that must require a client certificate.
- Forwarding the certificate header upstream when the backend does not need it.

---

## Related Docs

- [mTLS Configuration](../../../../ops-guide/infrastructure/mtls.md)
- [TLS Termination](../../../../ops-guide/gateway/tls/tls-termination.md)
- [Basic Auth](./basic-auth.md)
- [JWT Auth](./jwt-auth.md)
