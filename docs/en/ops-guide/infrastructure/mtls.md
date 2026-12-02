# mTLS Configuration

> **🔌 Edgion extension**
> 
> Downstream (client→Gateway) mTLS is configured through the `EdgionTls` CRD; it is not part of standard Gateway API.

Configure Mutual TLS (mTLS) so that the Gateway verifies the client certificate in addition to presenting its own server certificate. Edgion supports mTLS in two independent places: the **data plane** (client → Gateway) via `EdgionTls`, and the **control plane** (Controller ↔ Gateway gRPC) via `conf_sync_security`.

## Overview

In one-way TLS the client verifies the server. mTLS adds the reverse check: the server also verifies the client's certificate against a trusted CA.

```
one-way TLS:   client ──verify server cert──► Gateway
mTLS:          client ──verify server cert──► Gateway
               client ◄──verify client cert── Gateway
```

For the full `EdgionTls` schema (TLS version control, cipher suites, OCSP, session management) see [EdgionTls](../gateway/tls/edgion-tls.md). This page focuses on the mTLS-relevant fields.

## Configuration

Enable mTLS by adding a `clientAuth` block to an `EdgionTls` resource and attaching it to an HTTPS Listener.

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: mtls-config
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret              # Server certificate
  clientAuth:
    mode: Mutual                     # Require a valid client certificate
    caSecretRef:
      name: client-ca                # CA that signs trusted client certs
```

### clientAuth reference

| Parameter | Type | Default | Description |
|-----------|------|---------|-------------|
| `mode` | Enum | `Terminate` | Client authentication mode (see below) |
| `caSecretRef` | Object | none | CA certificate Secret. **Required** when `mode` is `Mutual` or `OptionalMutual` |
| `verifyDepth` | Integer | `1` | Certificate-chain verification depth (1-9) |
| `allowedSans` | Array\<object\> | none | Typed Subject Alternative Name allowlist (`type` + `value`) |
| `allowedCns` | Array\<String\> | none | Common Name allowlist |

#### `clientAuth.mode` values

| Mode | Description |
|------|-------------|
| `Terminate` | One-way TLS: only the server certificate is verified (default) |
| `Mutual` | Mutual TLS: the client **must** present a valid certificate |
| `OptionalMutual` | Optional mutual TLS: the client certificate is optional, but verified when provided |

### Attaching EdgionTls to a Listener

Reference the `EdgionTls` resource from the HTTPS Listener's `certificateRefs`, and set the `cert-provider` option so the Gateway uses the extended TLS stack:

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: main-gateway
  namespace: production
spec:
  gatewayClassName: edgion
  listeners:
    - name: https
      port: 443
      protocol: HTTPS
      tls:
        options:
          edgion.io/cert-provider: "edgion-tls"
        certificateRefs:
          - group: edgion.io
            kind: EdgionTls
            name: mtls-config
```

## CA Certificate Secret

The CA Secret holds the certificate that signs trusted client certificates:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: client-ca
  namespace: production
type: Opaque
data:
  ca.crt: <base64-encoded-ca-cert>
```

⚠️ Never commit real certificate or key material to source control. The values above are placeholders.

## Common scenarios

### 1. Strict mTLS (client certificate required)

Every client must present a certificate signed by the trusted CA, or the handshake is rejected:

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: strict-mtls
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret
  clientAuth:
    mode: Mutual
    caSecretRef:
      name: client-ca
---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: main-gateway
  namespace: production
spec:
  gatewayClassName: edgion
  listeners:
    - name: https
      port: 443
      protocol: HTTPS
      tls:
        options:
          edgion.io/cert-provider: "edgion-tls"
        certificateRefs:
          - group: edgion.io
            kind: EdgionTls
            name: strict-mtls
```

### 2. Optional mTLS (verify when present)

Allow both authenticated and anonymous clients, but verify any certificate that is offered — useful during a phased rollout:

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: optional-mtls
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret
  clientAuth:
    mode: OptionalMutual
    caSecretRef:
      name: client-ca
```

### 3. Restricting accepted client identities

Tighten `Mutual` mode further by allowing only specific client SANs or CNs:

```yaml
apiVersion: edgion.io/v1
kind: EdgionTls
metadata:
  name: restricted-mtls
  namespace: production
spec:
  hosts:
    - "api.example.com"
  secretRef:
    name: my-tls-secret
  clientAuth:
    mode: Mutual
    caSecretRef:
      name: client-ca
    verifyDepth: 2
    allowedSans:
      - type: DNS
        value: "client.example.com"
    allowedCns:
      - "Trusted Client"
```

## Testing with curl

```bash
curl --cert client.crt --key client.key \
     --cacert server-ca.crt \
     https://api.example.com/api
```

A client without a valid certificate is rejected at the TLS handshake when `mode: Mutual`.

## FAQ

### Q1: The handshake fails with "certificate required". What is wrong?

**A**: The Listener is in `Mutual` mode and the client did not present a certificate, or presented one not signed by the CA in `caSecretRef`. Verify the client cert chains to that CA, and that `caSecretRef` points at the correct Secret.

### Q2: My `EdgionTls` resource is ignored — the Gateway uses a plain certificate. Why?

**A**: The Listener must opt in with `tls.options."edgion.io/cert-provider": "edgion-tls"`. Without that option the Listener falls back to the built-in `certificateRefs` handling and the `EdgionTls` extension fields (including `clientAuth`) are not applied.

### Q3: How do I expose the verified client identity to the backend?

**A**: Set the `edgion.io/expose-client-cert: "true"` annotation on the `EdgionTls` resource. The Gateway then forwards client certificate information to the backend via request headers.

### Q4: The certificate Secret is in another namespace. What do I need?

**A**: Create a `ReferenceGrant` in the Secret's namespace authorizing the reference. See [Cross-Namespace Reference](./reference-grant.md).

---

## Control Plane mTLS (conf_sync gRPC)

In addition to data plane mTLS (client ↔ Gateway), Edgion supports mTLS for the **control plane gRPC channel** between Controller and Gateway (`conf_sync`). This protects configuration synchronization traffic from eavesdropping and spoofing.

### Generate Certificates

Use `edgion-cli gen-certs` to generate a certificate bundle. Each bundle is identified by a name (`--cert-name`, default `primary`) and placed in a `{name}/` subdirectory:

```bash
edgion-cli gen-certs --output file --output-dir certs/grpc/ --cert-name primary
```

This creates `certs/grpc/primary/` containing:

| File | Purpose |
|------|---------|
| `ca.crt` | CA certificate (distributed to both sides) |
| `ca.key` | CA private key (signing only, do not deploy) |
| `server.crt` / `server.key` | Controller server certificate |
| `client.crt` / `client.key` | Gateway client certificate |

The server certificate includes `localhost`, `127.0.0.1`, `::1` as default SANs. Add custom SANs for production:

```bash
edgion-cli gen-certs --output file --output-dir certs/grpc/ --cert-name primary \
    --server-san edgion-controller.edgion-system.svc.cluster.local
```

To pre-stage a secondary certificate set for rotation:

```bash
edgion-cli gen-certs --output file --output-dir certs/grpc/ --cert-name secondary \
    --server-san edgion-controller.edgion-system.svc.cluster.local
```

### Controller Configuration

Add to `edgion-controller.yaml`:

```yaml
conf_sync_security:
  active: primary              # Selects the active certificate set
  certs:
    - name: primary
      cert: certs/grpc/primary/server.crt
      key: certs/grpc/primary/server.key
      ca: certs/grpc/primary/ca.crt
    # Optional: pre-stage a secondary cert set for rotation
    - name: secondary
      cert: certs/grpc/secondary/server.crt
      key: certs/grpc/secondary/server.key
      ca: certs/grpc/secondary/ca.crt
```

Certificate paths are resolved relative to `work_dir`.

### Gateway Configuration

Add to `edgion-gateway.yaml`:

```yaml
conf_sync_security:
  active: primary
  certs:
    - name: primary
      cert: certs/grpc/primary/client.crt
      key: certs/grpc/primary/client.key
      ca: certs/grpc/primary/ca.crt
    # Optional: pre-stage a secondary cert set for rotation
    - name: secondary
      cert: certs/grpc/secondary/client.crt
      key: certs/grpc/secondary/client.key
      ca: certs/grpc/secondary/ca.crt
```

When mTLS is enabled, the Gateway automatically upgrades the `server_addrs` connection from `http://` to `https://`.

> **Etcd mode (HA, multiple controllers): manual certs with all-address SANs.**
> `auto_ca` is Kubernetes-only — it needs a `kube::Client` and provisions K8s Secrets, so on
> bare-metal/VM it fails at startup; etcd mode always uses manually-issued conf_sync certs.
> When `server_addrs` lists more than one controller, the **server certificate's SAN set must
> cover every controller address the gateway may rotate to** — the gateway derives the TLS
> verification hostname from the address it is currently connected to. Issue the cert with
> repeatable `--server-san` flags:
> ```bash
> edgion-cli gen-certs --output file --output-dir certs/grpc \
>   --server-san 10.0.0.11 --server-san 10.0.0.12
> ```
> A SAN set covering only the first controller **passes every single-controller test and
> fails exactly during a real failover** (the rotation lands on the second address and TLS
> verification rejects it), so the end-to-end failover integration test asserts it.

> **File-mode migration**: Move old singular `tls` blocks into the `certs` list.
> Select a named entry with `active`, or omit `active` when there is exactly one entry:
> ```yaml
> conf_sync_security:
>   active: primary
>   certs:
>     - name: primary
>       cert: certs/grpc/server.crt
>       key: certs/grpc/server.key
>       ca: certs/grpc/ca.crt
> ```

### Configuration Reference

**`[conf_sync_security]`** — top-level section

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `active` | String | — | Name of the active cert set. Required when multiple `[[certs]]` entries exist. |

**`[[conf_sync_security.certs]]`** — certificate set (array of tables)

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | String | — | Unique name for this cert set |
| `cert` | String | — | PEM certificate path (relative to work_dir) |
| `key` | String | — | PEM private key path |
| `ca` | String | — | CA certificate path (for verifying the peer) |
| `skip_tls` | Boolean | `false` | Emergency fallback: skip TLS, run plaintext (logs ERROR) |

### Certificate Selection

| Configuration | Active Certificate |
|--------------|-------------------|
| Single `[[certs]]` entry, no `active` | That entry (auto-selected) |
| Multiple `[[certs]]` entries + `active = "name"` | Entry matching `name` |
| Multiple `[[certs]]` entries, no `active` | Startup error |
| `active` names no `certs` entry | Startup error |
| No mTLS config | Startup failure (see the Behavior Matrix below) |

### Behavior Matrix

| Configuration | Result |
|--------------|--------|
| No `conf_sync_security` section | **Refuses to start** (non-zero exit, both Controller and Gateway) |
| Valid active cert | mTLS gRPC |
| `auto_ca: true` (Controller: alone; Gateway: **plus** selected `certs` paths) | mTLS gRPC (Controller's internal CA provisions the certs) |
| `auto_ca: true` with no cert paths, on the **Gateway** | Startup failure (`auto_ca` implies mTLS; the client cert must be readable from disk) |
| `active` not matching any cert name | Startup failure |
| Missing or invalid cert files | Startup failure (Controller) / connection failure with retry (Gateway) |
| `skip_tls: true` | Plaintext with ERROR-level warning logs |

### Migration: `conf_sync_security` is now required

The conf_sync channel streams **resolved Secrets** (TLS private keys, backend credentials)
from the Controller to the Gateway. Plaintext on that channel must therefore be an explicit,
audited choice — never the silent consequence of a forgotten config block.

Omitting `conf_sync_security` used to mean "plaintext gRPC". It now makes **both binaries
refuse to start** with a non-zero exit. If your deployment relied on the omitted section,
pick one before upgrading:

- **Kubernetes (recommended)**: enable the Controller's internal CA. The two sides are **not**
  symmetric — copying the Controller's block onto the Gateway makes the Gateway exit non-zero:

  ```yaml
  # Controller — auto_ca alone (it mints its own server identity in memory)
  conf_sync_security:
    auto_ca: true

  # Gateway — auto_ca AND the paths to the Controller-provisioned client cert
  # (Secret `edgion-conf-sync-certs`, mounted by the shipped manifests)
  conf_sync_security:
    auto_ca: true
    active: primary
    certs:
      - name: primary
        cert: /etc/edgion/conf-sync-certs/client.crt
        key: /etc/edgion/conf-sync-certs/client.key
        ca: /etc/edgion/conf-sync-certs/ca.crt
  ```

- **File-mode mTLS**: configure a selected `conf_sync_security.certs` entry with `cert` / `key` / `ca` paths.
- **Keep plaintext**: opt in explicitly.

```yaml
conf_sync_security:
  active: insecure
  certs:
    - name: insecure
      skip_tls: true    # INSECURE: plaintext conf_sync. Local dev / non-production only.
```

Plaintext (`skip_tls: true`) still logs an ERROR at startup on both ends and raises
`edgion_system_error_state{reason="skip_tls"}`, so the degraded state stays visible in
monitoring.

### Certificate Rotation

**In-place Gateway client renewal.** The first PEM block in the active Gateway
`ca` file must be the CA certificate that directly signed the renewed client
leaf. Its subject must match the leaf's issuer and its public key must verify
the signature. A root above an intermediate, or the issuer later in the bundle,
does not satisfy this check. When this condition holds, replace the active
`cert` and matching `key` with a currently valid pair. Healthy Watch streams
stay open. New TLS connections use the replacement after validation.

If refresh fails, the Gateway sets
`edgion_system_error_state{component="conf_sync_client",reason="cert_reload_invalid"}` to `1`.
A rejected watcher refresh also logs `conf_sync client cert reload rejected; keeping previous identity`.
An existing Watch can stay healthy, and a reconnect can still use the cached
leaf until it expires. After expiry, a new connection fails while the replacement is rejected.
The five-minute check retries a failed refresh, including one first detected on
a new connection. Once the files are usable again, a successful refresh clears
the gauge even if the files have the same modification times and sizes.

**Separate issuers.** If CA A signs Gateway client certificates and the Gateway's
`ca` file contains only CA B for verifying the Controller, renew before the old leaf expires:

1. Stage the renewed A-signed client chain and matching key at the active paths.
   Check that each replica sees the renewed leaf (compare its SHA-256 fingerprint)
   and that its `ca` file still contains B. The Controller must trust the client chain from A.
2. Restart one Gateway replica. At startup it loads the staged client identity and
   uses B to authenticate the Controller. The Controller verifies the offered client chain.
3. In that replica's **post-restart** logs, confirm mTLS is enabled and look for
   `List completed, starting watch` from a synchronized resource kind. This successful
   RPC on the new process verifies a fresh authenticated connection. Continue with
   the next replica only after this check passes.

Changing the Controller trust root revokes connections authenticated under the old root.

To stage two named sets for a switch with rollback:

1. Generate a new cert set: `edgion-cli gen-certs --cert-name secondary ...`
2. Add the `secondary` entry to both Controller and Gateway YAML, keeping `active: primary`
3. Restart both processes to validate the new cert files load correctly
4. Switch: set `active: secondary` in both configs and restart
5. If issues arise, revert `active: primary` and restart to roll back instantly

### Kubernetes Deployment

For K8s deployments, generate certificates as K8s Secrets:

```bash
edgion-cli gen-certs --output k8s --cert-name primary
```

Mount the secrets into Controller and Gateway pods, and reference the mount paths in the YAML configuration.

### Verification

After enabling mTLS, first check that both sides came up in the mode you intended:

```
# Controller log
conf_sync mTLS enabled for gRPC server

# Gateway log
conf_sync mTLS enabled for gRPC client
```

**These two lines prove intent, not a working link.** They are emitted at startup from each side's
own configuration, so they both appear even when the two ends cannot actually talk — a CA mismatch,
an expired leaf, or a SAN that does not match all produce two happy startup logs and a link that
never establishes. Worse, a Gateway in that state keeps serving traffic from its last-known config
and stays `Ready`, so nothing else looks wrong either.

For the mechanical proof, scrape each **Gateway**'s metrics listener (`:12090`):

```promql
edgion_system_error_state{component="conf_sync_client",reason="confsync_disconnected"} == 0
```

`0` on every Gateway means every one of them currently holds an established conf_sync stream to the
Controller — which is only possible if the mTLS handshake actually succeeded. A Gateway sitting at
`1` has not connected; check that Gateway's own logs, and the Controller's rate-limited
`conf_sync TLS handshake failed` WARN (it names the peer), for the reason.

You can also confirm by attempting a plaintext gRPC connection to the Controller's gRPC port — it should be rejected.

## Related documents

- [EdgionTls](../gateway/tls/edgion-tls.md)
- [TLS Termination](../gateway/tls/tls-termination.md)
- [Backend TLS](../../user-guide/http-route/backends/backend-tls.md)
- [edgion-cli gen-certs](../edgion-cli.md)
