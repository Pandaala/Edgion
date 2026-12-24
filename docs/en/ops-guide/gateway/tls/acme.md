# ACME Automatic Certificates

> **🔌 Edgion extension**
>
> `EdgionAcme` is an Edgion custom CRD (`edgion.io/v1`) that requests and renews TLS certificates over the ACME protocol (RFC 8555, e.g. Let's Encrypt) and can automatically create/update the matching EdgionTls and Secret. It is not part of standard Gateway API.

EdgionAcme runs an ACME client on the Controller: it registers an account, validates domain ownership, issues and renews certificates, writes them to a Kubernetes Secret, and optionally maintains an EdgionTls resource so the Gateway can serve them.

Built-in ACME supports **HTTP-01 only**, with no DNS-01 or DNS provider API integration. For DNS-01 or wildcard issuance, use cert-manager or another external issuer and reference its standard TLS Secret through Gateway/EdgionTls. Edgion already loads and hot-reloads these Secrets; no EdgionAcme resource is needed for externally managed certificates.

## Overview

Certificate issuance and activation are separate: the Gateway loads the certificate after its Secret is updated. The leader Controller serializes scheduling per EdgionAcme, persists retry checkpoints in status, and rechecks both its Kubernetes Lease term and current resource authority before ACME and Kubernetes side effects. Leadership or resource changes cooperatively cancel obsolete attempts. Requests already accepted by the CA cannot be recalled, and writes across multiple Kubernetes resources are not transactional.

```
EdgionAcme (Controller) --ACME order--> ACME server (Let's Encrypt)
   ├─ HTTP-01: token published in status -> Gateway serves /.well-known/acme-challenge/<token>
   └─ on success: write cert to storage.secretName, update EdgionTls (autoEdgionTls)
```

**Challenge types**

- **HTTP-01** validates ownership over `http://<domain>/.well-known/acme-challenge/<token>`. Suitable for one or more non-wildcard domains; the Gateway's HTTP listener must be publicly reachable.

**Current limitations**

- Only **ECDSA** keys are supported (`ecdsa-p256` / `ecdsa-p384`).
- Built-in issuance manages its own ACME account; externally issued TLS Secrets, including cert-manager output, are also supported.

## Quick Start

### Prerequisites

- The Controller is deployed with permission to read/write EdgionAcme, Secret, and EdgionTls.
- For HTTP-01: a reachable HTTP listener (typically port 80) and DNS that resolves the domain to that Gateway.
  You can keep [HTTP to HTTPS redirects](../http-to-https-redirect.md) enabled.
  The HTTP listener selected by `challenge.gatewayRef` serves matching active
  challenges directly before redirecting other requests.

### Minimal example (HTTP-01, staging)

Start against Let's Encrypt **staging** while you validate the flow — staging has high rate limits but issues untrusted certificates:

```yaml
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  name: example-acme
  namespace: production
spec:
  # Let's Encrypt STAGING — use for testing only (issues untrusted certs).
  server: "https://acme-staging-v02.api.letsencrypt.org/directory"
  email: admin@example.com
  privateKeySecretRef:
    name: example-acme-account
  domains:
    - example.com
    - www.example.com
  challenge:
    type: http-01
    gatewayRef:
      name: main-gateway
      namespace: production
  storage:
    secretName: example-com-tls
  autoEdgionTls:
    enabled: true
    parentRefs:
      - name: main-gateway
        sectionName: https
```

Once issuance succeeds, switch `server` to the production directory `https://acme-v02.api.letsencrypt.org/directory` (the default if you omit `server`) to obtain a trusted certificate.

After creation the Controller registers the ACME account (storing its key in `privateKeySecretRef`), runs the challenge, writes the certificate to `storage.secretName`, and creates/updates the EdgionTls.

## Configuration parameters

### Basic parameters

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `server` | String | Let's Encrypt production directory | ACME directory URL. Use the staging URL for testing |
| `email` | String | **Required** | Contact email for ACME account registration |
| `privateKeySecretRef` | Object | **Required** | Secret that stores the ACME **account** private key. Edgion creates it if missing; existing credentials are reused |
| `domains` | Array\<String\> | **Required** | Domains to request. Wildcard domains are not supported |
| `keyType` | Enum | `ecdsa-p256` | Certificate key algorithm. Allowed values: `ecdsa-p256` \| `ecdsa-p384` |
| `challenge` | Object | **Required** | Challenge configuration; see [Challenge configuration](#challenge-configuration) |
| `renewal` | Object | (defaults below) | Renewal timing; see [Renewal](#renewal) |
| `externalAccountBinding` | Object | none | External Account Binding for providers that require it (e.g. ZeroSSL); see [External Account Binding](#external-account-binding) |
| `storage` | Object | **Required** | Where the issued certificate is stored; see [Certificate storage](#certificate-storage) |
| `autoEdgionTls` | Object | (enabled) | Auto-create/update an EdgionTls; see [Auto EdgionTls](#auto-edgiontls) |

> Use separate Secrets for `privateKeySecretRef` (the ACME **account** key) and `storage.secretName` (the issued **certificate** and its private key). The Controller reuses the account key across renewals.

`privateKeySecretRef` and `externalAccountBinding.keySecretRef` accept `name` and
optional `namespace`, `group` and `kind`. Only core Kubernetes Secrets are
supported: omit `group` or set it to `""`, and
omit `kind` or set it to `Secret`. Omitted `namespace` uses the EdgionAcme
namespace. Other groups or kinds produce `Accepted=False` and
`ResolvedRefs=False` with reason `InvalidKind`, and block account restoration,
registration, and credential Secret reads/writes. A same-name Secret is never
used as a substitute for an unsupported target type.

A newly created account Secret has an EdgionAcme owner reference only when both
objects share a namespace and the EdgionAcme has a UID. Cross-namespace account
Secrets have no such owner reference and require operator-managed cleanup after
the account is no longer needed; deleting the EdgionAcme does not garbage-collect them.

### Challenge configuration

`challenge` supports only `type: http-01` and requires `gatewayRef`. Other challenge types and unknown fields are rejected.

**HTTP-01** (`type: http-01`):

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `gatewayRef` | Object | **Required** | Gateway HTTP listener attachment that serves the challenge response; `namespace`, `sectionName`, and `port` may narrow the target |
| `waitInsteadOfSelfCheck` | Duration | Self-check when omitted | Skip self-checks and wait this long before notifying the CA. Must be less than `10m`. Set `0s` for immediate activation |

Only selected plain-HTTP listeners can answer. If both `sectionName` and `port`
are present, both must match. A cross-namespace reference requires a
`ReferenceGrant` from `edgion.io/EdgionAcme` to
`gateway.networking.k8s.io/Gateway`; `allowedRoutes` is unrelated.

The Controller publishes the token in `status.activeChallenges`; the Gateway answers `http://<domain>/.well-known/acme-challenge/<token>` only for an unexpired challenge on its selected HTTP listener, with a matching domain and token, then stops intercepting that path.

**Upgrade note** — HTTP self-checks replace the previous five-second wait by default. The Controller resolves each pending domain using system DNS and connects directly to public HTTP port 80. Probes block private addresses, ignore proxy environment variables and reject redirects. Each request has a five-second timeout. All domains must return HTTP 200 with the exact expected body in three consecutive rounds, two seconds apart. Requests and intervals share a two-minute budget. Waiting for Kubernetes authority checks is accounted for separately. Successful checks cannot prove that every Gateway replica is ready.

On timeout, the Controller skips CA activation, attempts challenge cleanup and follows the usual retry policy. The reserved first-issuance attempt still counts. Inspect `status.lastFailureReason` and check Controller DNS, outbound connectivity and Gateway listener configuration.

If the CA can reach the public endpoint but the cluster cannot loop back to it or resolves it to a private address, set an explicit wait. The example preserves the previous five-second wait. Allow enough time for propagation or the CA may fail validation.

```yaml
spec:
  challenge:
    type: http-01
    gatewayRef:
      name: public-gateway
    waitInsteadOfSelfCheck: 5s
```

### Renewal

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `renewal.renewBefore` | Duration | Unset | Optional minimum lead time before expiry |
| `renewal.checkInterval` | Duration | `24h` | Maximum wait between checks, shortened to reach the renewal time. Zero falls back to 5 minutes. |
| `renewal.failBackoff` | Duration | `5m` | Base retry delay. Each consecutive failure multiplies the delay by four. |

By default, renewal starts when one third of the issued certificate's lifetime remains. Set `spec.renewal.renewBefore: 336h` to allow at least 14 days for renewal. A 21-day certificate then renews after 7 days, while a 90-day certificate still renews after 60 days. If the minimum covers the entire lifetime or the time remaining at publication, the Controller ignores it to avoid immediate reissuance. A 6-day certificate therefore renews after 4 days.

To avoid repeated orders, the Controller waits at least 24 hours or one third of the usable lifetime at publication, whichever is shorter. This limit takes precedence over the configured minimum. For example, a 14-day minimum on a certificate with 14 days and 10 minutes left triggers renewal after one day.

**Upgrade:** Apply the updated CRD before upgrading the Controller. Review every explicit `renewBefore` value. It now sets a lower bound on the lead time. For a 90-day certificate, `168h` used to trigger renewal 7 days before expiry and now triggers it 30 days before expiry. Remove any stored `renewBefore: 720h` to use the automatic policy without a minimum.

First issuance allows five attempts per spec generation. The default delays between attempts are 5 minutes, 20 minutes, 80 minutes and 5 hours 20 minutes.

When `status.secretName` matches the current `storage.secretName` and `status.certificateNotAfter` is valid, the Controller keeps retrying renewal even after expiry. Before expiry it limits the delay to half the remaining lifetime, then clamps it to 5 minutes through 24 hours. After expiry the same lower and upper bounds apply to exponential backoff. Restarts and leader changes respect the recorded `status.scheduler.nextRetryAt`.

If an older status lacks certificate details and all five attempts are exhausted, verify the destination Secret and use the [manual trigger](#manual-trigger).

### External Account Binding

Some ACME providers (for example ZeroSSL) require an External Account Binding (EAB) to associate the new account with an existing one:

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `externalAccountBinding.keyId` | String | **Required (when present)** | EAB key identifier from the provider |
| `externalAccountBinding.keySecretRef` | Object | **Required (when present)** | Reference to a Kubernetes Secret whose `hmacKey` data entry holds the base64url-encoded HMAC key from the provider |

To create the Secret:

```bash
kubectl create secret generic eab-hmac-key \
  --from-literal=hmacKey="<base64url-encoded-hmac-key-from-provider>" \
  -n production
```

```yaml
externalAccountBinding:
  keyId: "your-eab-key-id"
  keySecretRef:
    name: eab-hmac-key
    namespace: production
```

Omit `externalAccountBinding` entirely for Let's Encrypt, which does not require it.

### Certificate storage

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `storage.secretName` | String | **Required** | Name of the Secret for `tls.crt` and `tls.key` in the EdgionAcme namespace |

Choose an unused name for the first issuance. The Controller creates a TLS Secret and records the EdgionAcme name and UID. It updates only a TLS Secret marked as managed by ACME with that same name and UID. An ownership conflict leaves the Secret unchanged and sets the EdgionAcme phase to `Failed`. Check `status.lastFailureReason` for details.

Deleting an EdgionAcme leaves its certificate Secret in place. Recreating the EdgionAcme with the same name gives it a new UID. In that case, or when replacing a manual or older Secret without ownership metadata, choose a new `storage.secretName`.

Changing `storage.secretName` can leave the previous certificate's `Ready` status in place. Outside the renewal window, even an Admin trigger can leave the new Secret uncreated until renewal. Keep existing references in place until all three checks pass.

1. `status.phase` is `Ready`.
2. `status.secretName` matches the new `spec.storage.secretName`.
3. The new TLS Secret exists in the issuer namespace and contains a valid certificate for the expected domains and its matching private key.

Switch manually configured references only after these checks. Remove the old Secret only after verifying that no consumers still use it.

### Auto EdgionTls

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `autoEdgionTls.enabled` | Boolean | `true` | Create/update an EdgionTls for the issued certificate |
| `autoEdgionTls.name` | String | `acme-<EdgionAcme name>` | Name of the auto-created EdgionTls |
| `autoEdgionTls.parentRefs` | Array\<Object\> | none | Gateway listeners the auto-created EdgionTls attaches to |

## Common configuration scenarios

### 1. Multiple domains on one certificate (HTTP-01)

A single EdgionAcme can cover several non-wildcard domains in one certificate (SAN list):

```yaml
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  name: multi-domain-acme
  namespace: production
spec:
  email: admin@example.com
  privateKeySecretRef:
    name: multi-domain-acme-account
  domains:
    - example.com
    - www.example.com
    - api.example.com
  challenge:
    type: http-01
    gatewayRef:
      name: main-gateway
      namespace: production
  storage:
    secretName: multi-domain-tls
  autoEdgionTls:
    enabled: true
    parentRefs:
      - name: main-gateway
        sectionName: https
```

Each domain must resolve to the Gateway and pass its own HTTP-01 challenge.

### 2. Production issuance (Let's Encrypt prod)

Omit `server` to use the production directory by default. **Mind the rate limits** — validate with staging first (see Quick Start), then apply the production resource:

```yaml
apiVersion: edgion.io/v1
kind: EdgionAcme
metadata:
  name: example-acme-prod
  namespace: production
spec:
  # server omitted -> defaults to Let's Encrypt production.
  email: admin@example.com
  privateKeySecretRef:
    name: example-acme-account
  domains:
    - example.com
  challenge:
    type: http-01
    gatewayRef:
      name: main-gateway
      namespace: production
  storage:
    secretName: example-com-tls
  autoEdgionTls:
    enabled: true
    parentRefs:
      - name: main-gateway
        sectionName: https
```

## Manual trigger

After fixing DNS or network problems, use the Admin API to request an immediate check of issuance or renewal eligibility. Before the next attempt, an Admin trigger resets the current spec generation's persisted retry budget and bypasses an existing failure backoff. A metadata-only annotation (including `edgion.io/trigger`) is not an issuance command and does not reset the budget; changing the spec starts a new generation.

Admin triggers still require valid resource configuration and authorized HTTP-01 listener attachments. A certificate in `Ready` outside the calculated renewal window is not forcibly reissued. A successful response means only that the request was queued; inspect `status.phase` and `status.lastFailureReason` for the outcome.

### Admin API

> **Authentication required**: set `EDGION_TOKEN` to a Bearer token accepted by the Controller. If using `edgion-cli gen-token`, configure its SHA-256 output in the Controller's `cli_tokens` and grant `acme-trigger` on `Service`; generating a token alone does not register it. See [Federation RBAC — CLI Token RBAC](../../federation-rbac.md#cli-token-rbac).

Replace the address below with the Admin address of the leader Controller running the ACME service. The current `edgion-cli` has no `acme trigger` subcommand; use this HTTP request:

```bash
curl -X POST "http://<controller-admin>:12101/api/v1/services/acme/<namespace>/<name>/trigger" \
  -H "Authorization: Bearer $EDGION_TOKEN"
```

A successful response:

```json
{
  "success": true,
  "data": "ACME check triggered for production/example-acme"
}
```

If the ACME service is not running on the contacted replica (for example one that does not hold leadership), the request is not queued and the API returns HTTP 503 with the response below. Use the leader Controller's Admin address; if its service is not ready yet, retry after it becomes ready:

```json
{
  "success": false,
  "error": "ACME service not running; trigger for production/example-acme was not queued"
}
```

## Status and troubleshooting

### Status phases (`status.phase`)

| Phase | Meaning |
|-------|---------|
| `Pending` | No certificate yet — awaiting first issuance or retry |
| `Issuing` | ACME order in progress (validating or issuing) |
| `Ready` | Certificate issued and valid |
| `Renewing` | Renewal in progress |
| `Failed` | The last attempt failed. Check `status.scheduler.nextRetryAt` for a scheduled retry. After first issuance exhausts its attempts or a certificate ownership conflict occurs, resolve the cause and change the spec or use the [manual trigger](#manual-trigger). |

### Useful status fields

- `status.certificateSerial`, `status.certificateNotBefore`, `status.certificateNotAfter` — serial number and RFC 3339 validity bounds of the current certificate
- `status.lastFailureReason`, `status.lastFailureTime` — most recent failure detail
- `status.secretName`, `status.edgionTlsName` — the Secret and EdgionTls in use
- `status.accountUri` — the registered ACME account URI
- `status.scheduler` — read-only recovery checkpoint containing the observed spec generation, reserved attempt ID/count, attempt start time, and next retry time

### Common issues

1. **HTTP-01 fails** — confirm the domain resolves to the Gateway and its HTTP port (typically 80) is reachable from the internet. The Gateway must receive the published token via List-Watch and answer `/.well-known/acme-challenge/<token>`.
2. **Stuck in `Failed`** — read `status.lastFailureReason`, fix the cause, then use [Manual trigger](#manual-trigger) to re-run and reset the retry counter.
3. **Wildcard request rejected** — built-in HTTP-01 cannot validate wildcards. Use cert-manager or another external issuer and reference its TLS Secret.
4. **Rate-limited by the ACME server** — switch to the staging directory while testing; production Let's Encrypt enforces strict per-domain limits.

## Get help

If you run into problems:

1. Check the Status and troubleshooting section above
2. Check the Controller logs (ACME runs on the leader Controller)
3. Open an issue on GitHub

## Related documents

- [EdgionTls extension](./edgion-tls.md)
- [TLS Termination](./tls-termination.md)
- [HTTPS Listener](../listeners/https.md)
- [Federation RBAC](../../federation-rbac.md)
