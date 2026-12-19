# Federation RBAC

The Controller authorizes each operation that a Federation Center performs on the
Admin API by evaluating a `(verb, kind)` pair derived from the actual matched
route. This document explains the authorization model, the built-in default
policy, the startup enable switch, and common configuration examples.

## How it works

Every Center request (blind-proxy UI calls, sync operations, failover)
passes through the same authorization layer as local admin requests. Center is
assigned a restricted identity (`CenterRestricted`) whose allowed operations are
governed by the `[center].rbac` configuration block. The local admin token maps to
an allow-all (wildcard) policy — Center authorization does not affect it.

Authorization is decided per `(verb, kind)`:

- **verb** — the operation type: `get`, `list`, `list-keys`, `watch`, `create`,
  `update`, `delete`, `failover`, `server-info`, `diagnostics`, etc.
- **kind** — the PascalCase resource Kind (e.g., `EdgionConfigData`, `HTTPRoute`,
  `RegionRoute`). Kind matching is **case-sensitive**; use the canonical PascalCase
  spelling. Verbs are case-insensitive.

Controller RBAC rules cannot restrict access by namespace or object name.
This limit also applies to [CLI tokens](#cli-token-rbac).

## Built-in default (when `rbac` is omitted)

When `[center]` is configured but the `rbac` field is absent, a safe built-in
default policy applies automatically:

| Verb(s) | Kinds | Allowed |
|---------|-------|---------|
| `get`, `list`, `list-keys` | All resource kinds **except** `Secret` | Yes |
| `get`, `list`, `watch`, `list-keys` | `Secret` | **No** — credential safety |
| `create`, `update`, `delete` | `EdgionConfigData` | Yes |
| `create`, `update`, `delete` | Any other kind | No |
| `list`, `watch`, `failover` | `RegionRoute` (synthetic label, not a resource kind) | Yes |
| `server-info` | `NonResource` (synthetic label, not a resource kind) | Yes |
| `diagnostics`, and everything else | Any | No |

Key notes:

- `EdgionTls` **is** readable under the default (TLS configuration, not raw key
  material exposed via Secret). Only the `Secret` kind is excluded.
- The `EdgionConfigData` write grant covers **all** plugin metadata, not only
  region-route or IP-restriction records. This is a known limitation of the
  kind-level granularity.
- `RegionRoute` is a synthetic classifier label. `list` covers
  `GET /api/v1/region-routes/effective`, `watch` covers federation subscriptions
  and `failover` covers the POST failover endpoint. No route uses `(get, RegionRoute)`.

When an explicit `rbac` block is present it **fully overrides** the built-in
default. There is no merging.

## `center.enabled` kill-switch

```yaml
center:
  enabled: false   # default: true
```

Set `enabled: false` and restart the Controller to disable its federation client.
All `[center]` fields, including `rbac` and `address`, are read at startup.
Restart every Controller replica that uses the changed configuration. Resource
updates and certificate rotation continue through their existing watch paths.

## Authorization examples

### 1. Default (omit `rbac`)

Covers Center's automated operations (IP-restriction sync, region-route sync,
failover) and read access to all resource kinds except `Secret`. Suitable for
most standard deployments.

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  # rbac omitted — built-in default applies
```

### 2. Strict read-only

Use when: Center is allowed to observe resources for dashboard/audit purposes
only, with no write access and no failover.

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      - verbs: [get, list]
        kinds: [HTTPRoute, GRPCRoute, TCPRoute, Service, EdgionConfigData,
                EdgionGatewayConfig, EdgionTls]
      - verbs: [list, watch]
        kinds: [RegionRoute]
```

Note: enumerate concrete kinds explicitly. Do **not** use `kinds: ["*"]` with
read verbs — see [Security notes](#security-notes).

### 3. Region-route and IP-restriction management only

Use when: Center manages region-routing and IP-restriction policy (including
region-route failover) but should have no read access to other resources.

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      - verbs: [get, list, create, update, delete]
        kinds: [EdgionConfigData]
      - verbs: [failover]
        kinds: [RegionRoute]
```

### 4. Full control — with security warning

Use when: **trusted internal deployments only, where the Center operator and the
Controller operator are the same team and you accept the risks listed below.**

> **WARNING — read the [Security notes](#security-notes) before enabling this.**
> Wildcard reads can expose sensitive resources. Wildcard verbs include writes.
> `"*":"*"` is equivalent to granting Center full control of the Controller.

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      - verbs: ["*"]
        kinds: ["*"]
```

### 5. Custom least-privilege

Use when: you have a specific set of Center features enabled and want to grant
exactly what is needed — nothing more.

```yaml
center:
  address: "https://center.example.com:12251"
  name: "ctrl-1"
  cluster: "prod"
  security:
    active: primary
    certs:
      - name: primary
        cert: certs/grpc/primary/client.crt
        key: certs/grpc/primary/client.key
        ca: certs/grpc/primary/ca.crt
  rbac:
    allow:
      # Center sync: read and write plugin metadata
      - verbs: [get, list, create, update, delete]
        kinds: [EdgionConfigData]
      # Regional failover
      - verbs: [failover]
        kinds: [RegionRoute]
      # Dashboard read: enumerate specific kinds only
      - verbs: [get, list]
        kinds: [HTTPRoute, GRPCRoute, Service, EdgionGatewayConfig]
```

## Security notes

### Sensitive data in read responses

Controller HTTP Secret reads use the same diagnostic view for local tokens and
federated requests across Kubernetes, filesystem and etcd. Compare the same
object's UID and `metadata.resourceVersion` on successive reads. A version
change can reflect metadata alone. It does not establish that credentials
changed or that the Gateway loaded them.

GET and list retain the Secret type and key names, replace each `data` and
`stringData` value with `[redacted]`, and set `redacted: true`. Secret responses
omit labels and annotations, including in metadata-only key lists. Create and
update reject marked views or literal mask values with HTTP 400. Use the
original manifest for writes. Existing write permissions still apply.

The default federation policy denies Secret access. Other readable resource
kinds may still contain sensitive data. An explicit `rbac` replaces the default.
Federation Watch currently accepts only `RegionRoute` and rejects Secret
subscriptions even with a wildcard grant.

**List the kinds each reader needs.** Examples 2 and 5 show how to do this.

### Wide write grants

- Write grants (`create`, `update`, `delete`) let Center mutate resources of the
  granted kinds. A `EdgionConfigData` write grant covers **all** plugin metadata
  objects, not only specific ones.
- `server-info` and `diagnostics` expose process and configuration details.

### Scope of Kubernetes Secret writes

The default federation policy denies Secret reads and writes. The local admin
token grants full access. Rules in `cli_tokens` or an explicit `center.rbac` can
grant `create`, `update` or `delete` on Secrets, including through matching
wildcards. Redacting read responses does not restrict those writes.

In the standard Kubernetes deployment, the Controller writes using its own
ServiceAccount. The caller's personal Kubernetes RoleBindings do not apply.
All callers share the Controller's `watch_namespaces` setting. The default
`[]` covers all namespaces. Kubernetes also checks the Controller's permissions.

For example, suppose the Controller can update Secrets in both `test` and
`prod`. A CI job that normally deploys only to `test` can use a token with
`update Secret` to request changes to production credentials. Successful
write logs identify the operation and target but omit the calling token's
name and the end user's identity.

If a team should manage only `test`, grant its own Kubernetes identities the
required permissions through a [RoleBinding](https://kubernetes.io/docs/reference/access-authn-authz/rbac/#rolebinding-and-clusterrolebinding)
in `test` and have the team use the Kubernetes API directly. Before narrowing
the Controller's own Secret write permissions, check which namespaces and
verbs it needs for internal CA rotation, ACME certificates and managed credentials.

### Canonical kind casing

Kind names in the `rbac` block are matched **case-sensitively** against the
canonical PascalCase Kind name. Lowercase or alias spellings (e.g.,
`edgionconfigdata`, `httpRoute`) silently never match. Always use the canonical
form: `EdgionConfigData`, `HTTPRoute`, `GRPCRoute`, `RegionRoute`, `Service`,
`EdgionTls`, etc.

---

## CLI Token RBAC

Reserve Controller Admin API access for platform administrators and trusted
automation. Any HTTP client can use a CLI token. Issue a separate token to
each job with only the verbs and resource kinds it needs. Keep the admin
token private.

**Do not issue Controller tokens to application users who require namespace
isolation.** Even if a job specifies `-n test`, the token holder can select
another namespace. See [Scope of Kubernetes Secret writes](#scope-of-kubernetes-secret-writes).

The authorization model is identical to [Center RBAC](#how-it-works): each
token carries a `[center].rbac`-style `FedRbacConfig` (same `verbs × kinds`
taxonomy, same default-deny behavior, same canonical-casing rules). See the
[verb and kind reference](#how-it-works) above for the full list of verbs and
the casing rules.

### Minting a token

```bash
# 1. Generate a new token (32 CSPRNG bytes, URL-safe base64, edg_ prefix)
edgion-cli gen-token
```

Output:

```
Token (use with --token or EDGION_TOKEN):
  edg_<base64url>

SHA-256 (paste into controller cli_tokens[].token_sha256):
  <64 lowercase hex chars>
```

The SHA-256 is computed over the **full `edg_`-prefixed token** — the exact
string sent as `Authorization: Bearer <token>`. This is the value to paste into
the config.

### Controller configuration

Add a `cli_tokens` block to the Controller YAML config (can coexist with `center`
and `admin_token`):

```yaml
cli_tokens:
  # Read-only — safe for monitoring pipelines
  - name: monitor-bot
    token_sha256: "<SHA-256 from gen-token>"
    rbac:
      allow:
        # Enumerate concrete kinds; NEVER use kinds: ["*"] with read verbs.
        - verbs: [get, list]
          kinds: [HTTPRoute, GRPCRoute, TCPRoute, Service,
                  EdgionGatewayConfig, EdgionTls, EdgionConfigData]

  # Scoped read-write — manages plugin metadata
  - name: plugin-manager
    token_sha256: "<SHA-256 from gen-token>"
    rbac:
      allow:
        - verbs: [get, list, create, update, delete]
          kinds: [EdgionConfigData]
```

Restart the Controller after editing its configuration. For the standard Kubernetes deployment:

```bash
kubectl -n edgion-system rollout restart deployment/edgion-controller
kubectl -n edgion-system rollout status deployment/edgion-controller
```

### Using a CLI token

```bash
# Via flag (long-only; -t is taken by --target)
edgion-cli --token edg_<base64url> get httproute

# Via environment variable (preferred for CI — avoids token in shell history)
export EDGION_TOKEN=edg_<base64url>
edgion-cli get httproute -n production
```

Precedence: `--token` > `EDGION_TOKEN` > cached login token (`~/.edgion/token`,
written by `edgion-cli login --token`).

Validation is lazy: the first real request returns `401 Unauthorized` (unknown
token) or `403 Forbidden` (permission denied). The only public auth endpoint is
`GET /api/v1/auth/status`.

### Security notes

**1. Limit both verbs and kinds.**
`verbs: ["*"]` covers all operations on the kinds in that rule. Combining it
with `kinds: ["*"]` grants full admin access. List the verbs and kinds each job needs.

**2. Limit read access.**
Secret HTTP reads still reveal names and versions. See
[Sensitive data in read responses](#sensitive-data-in-read-responses).

**3. Verb and kind strings are canonical-cased.**
Verb strings are matched case-insensitively (`get`, `GET`, and `Get` all work).
Kind strings are matched **case-sensitively** against the canonical PascalCase
Kind name. A miscased kind (e.g. `edgionconfigdata`) silently never matches any
request. Always use canonical PascalCase: `EdgionConfigData`, `HTTPRoute`, `Service`, etc.

**4. Token rotation.**
Replace `token_sha256` in the config and restart every Controller replica.
Each instance uses its startup token table until it exits; revocation is complete
only after all instances have restarted with the new configuration. Coordinate
distribution of the new `edg_` token with that rollout.

**5. `--token` and `EDGION_TOKEN` are intended for CI/automation.**
They do **not** touch `~/.edgion/token` (no caching — they are ephemeral
per-invocation). The cached login token is unaffected. Prefer `EDGION_TOKEN`
over `--token` to avoid leaking the token in shell history or process listings.

**6. Migration: no-auth mode was removed.**
Deployments that previously bypassed authentication must now configure an
`admin_token` (or `EDGION_ADMIN_TOKEN`) and/or `cli_tokens`. When neither is set,
the Admin API fails closed with 503. See the
[Controller configuration](configuration/controller-config.md#authentication)
guide for the token-only auth model and the upgrade path.

**7. `list-keys` reveals resource names.**
The `list-keys` verb exposes resource names (and namespace/kind metadata) even
when full `get` or `list` access is not granted. If the existence of resource
names is sensitive, treat `list-keys` as a read grant and enumerate kinds
explicitly rather than using `kinds: ["*"]`.

**8. `EDGION_TOKEN` / `--token` do not use the cached session token.**
These paths bypass `ensure_auth` entirely and do not read from or write to
`~/.edgion/token`. Each invocation is fully stateless with respect to the
local token cache.

**9. Reserve test endpoints for isolated test environments.**
The Controller registers bulk cleanup and debug routes only in `--test-mode`.
They still require `wipe-all` or `debug` on `NonResource`. The `wipe-all`
operation can delete multiple resource kinds, including Secrets. Never
enable test mode in production.

### Configuration schema reference

See [Controller Configuration](configuration/controller-config.md#cli-tokens----static-cli-tokens) for
the full field reference and a two-token example.

---

## Related documents

- [Controller Configuration](configuration/controller-config.md)
- [edgion-cli](edgion-cli.md)
