---
name: acme-features
description: Full EdgionAcme CRD schema: Let's Encrypt automatic certificate issuance, renewal, HTTP-01 challenges.
---

# EdgionAcme Resource

> API: `edgion.io/v1` | Scope: Namespaced

EdgionAcme implements automatic certificate management via the ACME protocol (Let's Encrypt and similar), supporting HTTP-01 challenges.

## Full Schema

```yaml
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  name: my-acme
  namespace: default
spec:
  server: "https://acme-v02.api.letsencrypt.org/directory"   # ACME server
  email: "admin@example.com"                                  # Required: contact email
  domains:                                                     # Required: certificate domain list
    - "example.com"
    - "www.example.com"

  keyType: ecdsa-p256                                          # Certificate key algorithm

  challenge:                                                   # tagged enum: type=http-01
    type: http-01
    gatewayRef:                                                # Gateway reference required by HTTP-01
      name: my-gateway
      namespace: default

  renewal:
    # renewBefore: 336h                                        # Optional 14-day minimum lead
    checkInterval: 24h                                         # Renewal check interval (GEP-2257 duration)
    failBackoff: 5m                                            # Backoff after failure (GEP-2257 duration)

  # externalAccountBinding:                                    # EAB (optional)
  #   keyId: "kid123"
  #   keySecretRef:                                            # Secret.data.hmacKey = base64url HMAC key
  #     name: eab-hmac-key
  #     namespace: default

  storage:
    secretName: "my-acme-cert"                                 # Secret name for storing the certificate

  autoEdgionTls:
    enabled: true                                              # Auto-create EdgionTls
    name: "acme-my-acme"                                       # EdgionTls name
    parentRefs:                                                # EdgionTls parentRefs
      - name: my-gateway
        sectionName: https
```

## spec Field Details

### Basic Fields

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | `String` | Let's Encrypt production | ACME directory URL |
| `email` | `String` | **Required** | ACME account registration email |
| `domains` | `Vec<String>` | **Required** | Certificate domain list |
| `keyType` | `AcmeKeyType` | `ecdsa-p256` | Key algorithm |

**AcmeKeyType enum**:

| Value | Description |
|-------|-------------|
| `ecdsa-p256` | ECDSA P-256 (default, recommended) |
| `ecdsa-p384` | ECDSA P-384 |

### challenge — Challenge Configuration

Both `privateKeySecretRef` and `externalAccountBinding.keySecretRef` use
`SecretObjectReference`: required `name`, optional `namespace`, `group` and `kind`.
Only core Secrets are supported. Omitted or empty `group` selects the core API
group; omitted `kind` defaults to `Secret`. An explicit non-empty group
(including `"core"`) or a kind other than `Secret` is invalid. Omitted
`namespace` selects the EdgionAcme namespace. Unsupported targets report
`Accepted=False` and `ResolvedRefs=False/InvalidKind`; they never select a
same-name Secret or permit account registration/restoration. The handler and
background service share actual-owner fields for this target check across all
ingest modes. Source/target names and namespaces must pass canonical strict
identity validation; explicit empty namespace is invalid. Omitted owner namespace
means default. Returned API Secret metadata must match the declared identity
before credentials are consumed. These rules add no EAB Grant policy.

`challenge` supports only `type: http-01` and requires `gatewayRef`. Unknown fields and other challenge types are rejected.

**HTTP-01** (`type: http-01`):

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `gatewayRef` | `ParentReference` | Yes | Gateway HTTP listener attachment used to respond to the ACME challenge; supports `namespace`, `sectionName`, and `port` |
| `waitInsteadOfSelfCheck` | GEP-2257 duration | No | Omit for HTTP self-checks. An explicit value below `10m` skips probes and delays activation. `0s` skips both probes and delay. |

Only selected `HTTP` listeners may serve the token. If both `sectionName` and
`port` are set, both must match. Cross-namespace references require a
`ReferenceGrant` allowing `edgion.io/EdgionAcme` to reference
`gateway.networking.k8s.io/Gateway`. Gateway `allowedRoutes` does not apply.

### renewal — Renewal Configuration

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `renewBefore` | `String` | Unset | Optional minimum lead. Use the greater of one third of actual lifetime and this minimum. Ignore a minimum covering the lifetime or remaining time at publication. Reserve at least the shorter of 24h and one third of the usable lifetime before renewal. |
| `checkInterval` | `String` | `"24h"` | Renewal check interval (GEP-2257 duration) |
| `failBackoff` | `String` | `"5m"` | Backoff after failure (GEP-2257 duration) |

### storage — Certificate Storage

| Field | Type | Description |
|-------|------|-------------|
| `secretName` | `String` | Required name of the certificate Secret in the EdgionAcme namespace |

The Controller creates a missing TLS Secret with a create-only request. Updates
require type `kubernetes.io/tls`, the labels `edgion.io/managed-by=acme` and
`edgion.io/acme-resource=<EdgionAcme name>`, and a matching nonempty
`edgion.io/acme-resource-uid` annotation. These markers are Controller-managed.
An ownership conflict leaves the Secret unchanged and sets the phase to `Failed`.
The Controller adds no owner reference to the certificate Secret, so it survives
EdgionAcme deletion. A recreated issuer has a new UID. Use a fresh Secret name
for that issuer or when replacing unmanaged or unmarked certificates, then
switch manual references only after Ready, a matching status.secretName and
verification of the new TLS Secret. Renaming the destination alone can leave
the previous Ready phase in place until the renewal window.

### autoEdgionTls — Auto EdgionTls

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | `bool` | `true` | Automatically create/update an EdgionTls resource |
| `name` | `String?` | `acme-{name}` | EdgionTls resource name |
| `parentRefs` | `Vec<ParentReference>?` | — | Gateway attachment points for the EdgionTls |

## Status Schema

```yaml
status:
  phase: Ready                                     # Pending | Issuing | Ready | Renewing | Failed
  certificateSerial: "1234567890"
  certificateNotBefore: "2026-03-22T00:00:00Z"     # Validity start
  certificateNotAfter: "2026-06-20T00:00:00Z"      # Expiration time
  lastRenewalTime: "2026-03-22T00:00:00Z"
  lastFailureReason: ""
  lastFailureTime: ""
  secretName: "my-acme-cert"
  edgionTlsName: "acme-my-acme"
  accountUri: "https://acme-v02.api.letsencrypt.org/acme/acct/123"
  activeChallenges:                                # In-flight HTTP-01 challenge tokens
    - domain: "example.com"
      token: "..."
      keyAuthorization: "..."
      expireAt: 1700000000
```

`activeChallenges` is written by `AcmeService` via the `/status` subresource SSA (with a dedicated fieldManager `edgion-acme-challenges`). The Gateway serves a token only when its domain, expiry, physical listener and current logical Gateway/listener all match. Non-empty only while HTTP-01 is in flight. Operators must not write it manually.

**AcmeCertPhase enum**:

| Phase | Description |
|-------|-------------|
| `Pending` | Waiting for the first issuance |
| `Issuing` | ACME issuance in progress |
| `Ready` | Certificate is valid |
| `Renewing` | Renewal in progress |
| `Failed` | Last operation failed |

## Operational Constraints

- The ACME service only runs on the **Leader** Controller.
- HTTP-01 challenges require port 80 of the Gateway to be reachable.
- Built-in ACME rejects wildcard domains. For DNS-01/wildcard issuance, use cert-manager or another external issuer and reference its TLS Secret through Gateway/EdgionTls. Edgion hot-reloads those Secret updates.


Generated certificate and enabled auto-EdgionTls destination names/namespaces must
pass canonical Kubernetes identity validation. Omitted source namespace defaults
to `default`; explicit empty values are invalid. Every active destination is
validated before output publication. Both outputs use the EdgionAcme namespace.
The generated EdgionTls `parentRefs` are the
auto resource's attachments, not the HTTP-01 challenge attachment. When automatic
TLS is disabled its unused name does not block certificate storage.
