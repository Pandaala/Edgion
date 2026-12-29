# edgion-cli Command Line Tool

`edgion-cli` is Edgion's command line management tool for viewing and managing gateway resource configurations.

> **Who should have management access?** Reserve Controller Admin API access for platform administrators and trusted automation. The admin token grants full access. Give each automation job a separate [CLI token](federation-rbac.md#cli-token-rbac) with only the verbs and resource kinds it needs.
>
> Do not issue Controller tokens to application users who should manage only their own namespace. The CLI flag `-n` and the manifest field `metadata.namespace` select the target. Neither restricts the token. On Kubernetes, have users run `kubectl` with their own identities and grant access through a RoleBinding in the target namespace.

## Installation

The compiled binary is located at `target/release/edgion-cli` or `target/debug/edgion-cli`.

## Basic Usage

```bash
edgion-cli [OPTIONS] <COMMAND>
```

### Global Options

| Option | Short | Description | Default |
|--------|-------|-------------|---------|
| `--target` | `-t` | Target API type | `center` |
| `--server` | - | Server address | Auto-selected based on target |
| `--socket` | - | Unix socket path | - |
| `--token` | - | Static CLI token (long-only; `-t` is taken by `--target`) | - |
| `--ca-cert` | - | PEM file of CA certificates for an `https://` server; replaces the OS CA bundle. Also `EDGION_CA_CERT` (see below) | - |
| `--help` | `-h` | Show help information | - |
| `--version` | `-V` | Show version information | - |

Without `--ca-cert`, an `https://` `--server` is verified against the host's OS CA bundle at a fixed path
(the first existing of `/etc/ssl/certs/ca-certificates.crt`, `/etc/pki/tls/certs/ca-bundle.crt` and `/etc/ssl/cert.pem`); `SSL_CERT_FILE` and the macOS Keychain are not consulted. On a host
without such a bundle the CLI prints a warning and HTTPS verification fails.

For a server certificate issued by a private CA, pass that CA with `--ca-cert <PATH>`
(or set `EDGION_CA_CERT`; the flag wins, and an empty value means unset):

- Only the certificates in that file are trusted; the OS bundle is not added. This
  also applies to an `https://` proxy from `HTTPS_PROXY`: add the proxy's CA to the
  file.
- The file may contain several certificates and text between them (comments,
  `openssl x509 -text` output). Duplicates are ignored; at most 1024 distinct
  certificates (1 MiB as PEM) are accepted. `TRUSTED CERTIFICATE` blocks are not
  supported; convert the whole file with `openssl storeutl -certs <file>` (OpenSSL 3).
- It can be a pipe, for example a CA stored in a Kubernetes Secret:
  `--ca-cert <(kubectl -n <namespace> get secret <name> -o jsonpath='{.data.ca\.crt}' | base64 -d)`.
- Every command that contacts the Edgion server reads it, even for an `http://`
  server, and fails if it is missing, unreadable or invalid. `login` instead warns
  and skips its server probe; the token is still saved. Commands that do not contact
  the Edgion server (`gen-certs`, `gen-token`, `wasm`, `waf`) never read it.

```bash
edgion-cli --server https://edgion-controller.example.com:12101 --ca-cert ./corp-ca.pem get httproute
```

`edgion-cli` authenticates to the Controller Admin API with a Bearer token.
The CLI does not support password or OIDC login. It accepts the local admin
token or an `edg_`-prefixed `cli_tokens` entry. It checks these sources in order.

1. `--token <TOKEN>` flag (long-only; `-t` is taken by `--target`)
2. `EDGION_TOKEN` environment variable (avoids exposing the token in shell history)
3. The cached login token at `~/.edgion/token`, written by `edgion-cli login --token`

Validation is lazy: the first request returns `401` (unknown token) or `403`
(permission denied). The only public auth endpoint is `GET /api/v1/auth/status`.

## Target Types

`--target` (`-t`) selects the configuration view. Use `--server` to override the address of the instance serving that view.

| Target | Configuration view | Default port | Commands |
|--------|--------------------|--------------|----------|
| `center` (default) | Source configuration stored by the Controller | 12101 | `cert`, `get`, `apply`, `delete`, `diff`, `diagnostics`, `server-info`, `fleet-sync-status` |
| `server` | Processed configuration published by the Controller | 12101 | `cert`, `get`, `route-status` (read-only) |
| `client` | Configuration cached on the selected Gateway instance | 12001 | `cert`, `get` (read-only) |

### Usage Examples

```bash
# Read the stored route and the version published by the local Controller.
# Use a Controller token with get permission for HTTPRoute.
edgion-cli get httproute my-route -n prod -o yaml
edgion-cli -t server get httproute my-route -n prod -o yaml

# Read the same route from one Gateway. Set GATEWAY_ADMIN_URL to that
# instance's Admin API address and EDGION_GATEWAY_ADMIN_TOKEN to its token.
EDGION_TOKEN="${EDGION_GATEWAY_ADMIN_TOKEN:?}" \
  edgion-cli -t client --server "${GATEWAY_ADMIN_URL:?}" get httproute my-route -n prod -o yaml
```

## Command Reference

### wasm - Local inspection and Envoy migration

The `wasm` command group is entirely local. It does not resolve a CLI token,
create an Admin API client, authenticate, or make network requests.

```bash
edgion-cli wasm inspect --file ./plugin.wasm --format text
edgion-cli wasm inspect --file ./plugin.wasm --format json

edgion-cli wasm convert-envoy \
  --file ./envoy-wasm.yaml \
  --format yaml \
  --report ./conversion-report.json
```

`inspect` accepts `text`, `json`, or `yaml`. It reads at most 64 MiB and returns
non-zero for a malformed or incompatible module while still printing its
compatibility report.

Report version 2 names `edgion-proxy-wasm-http-v1` and labels the assessment
`static_load_compatibility`. `compatible: true` does not certify execution or
instantiation. Inspect import/hook support and warnings: `accepted_noop` calls
return OK without semantics; `known_unsupported_trap` calls trap if invoked.
Text output escapes control characters in module-provided names and diagnostics
to keep them from becoming terminal commands or extra report lines. Structured
JSON/YAML reports retain the original values.

`convert-envoy` accepts one `envoy.filters.http.wasm` wrapper, its v3
`typed_config`, or one bare `envoy.extensions.wasm.v3.PluginConfig`. It does not
walk a bootstrap, listener, or filter chain. Stdout pairs `artifact` (an EdgionConfigData resource) with `plugin` (the matching Wasm configuration). Create the artifact in the plugin namespace. Use `plugin` as the `config` of a `requestPlugins` Wasm entry and select the hooks. Stage local files relative to `work_dir/wasm/` on every Gateway.

Conversion is strict and has no lossy override. Unsupported runtime, context
identity, a non-empty Envoy plugin name, environment/capability injection, cluster-based remote fetch,
reload/cache behavior, ambiguous oneofs, unknown fields, and arbitrary
`google.protobuf.Any` payloads are blockers. On a blocker, no configuration is
written to stdout, the optional JSON report is still created, and the command
returns non-zero. Reports are created with no-overwrite semantics.
Without `--report`, the same structured report is written to stderr so stdout
remains reserved for the generated configuration.

Envoy exposes a non-empty `PluginConfig.name` to the guest as `plugin_name`.
Edgion's `plugin_name` property is fixed to `Wasm`, and an Edgion resource name
does not replace it, so the converter accepts only an empty Envoy plugin name.
An empty Envoy name remains convertible, but the report warns that Envoy would
expose an empty `plugin_name`; test that the guest does not depend on it.

An empty Envoy runtime is allowed with a warning and resolves explicitly to
Edgion's Wasmtime runtime. Every valid Envoy v3 remote `HttpUri` requires a
non-empty cluster, whose transport and security semantics cannot be recovered,
so remote sources always block automatic output. The report may show a
tentative URL, timeout, retry-attempt, and base-backoff mapping to aid manual
migration; it is not a compatible generated configuration.

This is a migration assistant, not proof of seamless Envoy compatibility.
Edgion uses its documented Wasmtime host ABI, fail-closed behavior differs,
guest callouts default to disabled, and upstream response bodies remain
streaming and visible only as individual chunks. The converter never downloads
the remote module, reads the referenced source file, resolves a cluster or
Secret, reads environment variables, or changes response buffering policy.

### get - Retrieve Resources

Get a single resource or list resources.

```bash
edgion-cli get <KIND> [NAME] [OPTIONS]
```

**Parameters:**
- `KIND`: Resource type (e.g., httproute, service, gateway)
- `NAME`: Resource name (optional; lists all if not specified)

**Options:**
- `-n, --namespace <NS>`: Specify namespace
- `-o, --output <FORMAT>`: Output format (table, json, yaml, wide)

**Examples:**

```bash
# List all HTTPRoutes
edgion-cli get httproute

# List HTTPRoutes in a specific namespace
edgion-cli get httproute -n production

# Get a specific resource in YAML format
edgion-cli get httproute my-route -n default -o yaml

# Get a specific resource in JSON format
edgion-cli get service backend-svc -n default -o json
```

**Supported resource types:**

| Type | Description |
|------|-------------|
| httproute | HTTP routing rules |
| grpcroute | gRPC routing rules |
| tcproute | TCP routing rules |
| udproute | UDP routing rules |
| tlsroute | TLS routing rules |
| service | Kubernetes Service |
| endpointslice | EndpointSlice |
| endpoint | Endpoints |
| gateway | Gateway resource |
| gatewayclass | GatewayClass resource |
| edgiontls | Edgion TLS configuration |
| edgionplugins | Edgion HTTP plugin configuration |
| edgionstreamplugins | Edgion Stream plugin configuration |
| edgionconfigdata | Plugin metadata |
| linksys | LinkSys configuration |
| referencegrant | ReferenceGrant |
| backendtlspolicy | BackendTLSPolicy |
| edgiongatewayconfig | Edgion Gateway configuration |

### cert - Check downstream certificate rotation

```bash
edgion-cli cert list -n shop --limit 10
edgion-cli cert get site -n shop -o json
edgion-cli -t client --server "${GATEWAY_ADMIN_URL:?}" cert get site -n shop -o yaml
```

For `-t client cert`, use `--token` or set `EDGION_GATEWAY_ADMIN_TOKEN`. This command ignores `EDGION_TOKEN` and the Controller login cache.

For `cert`, both `center` (default) and `server` read the Controller's in-memory
view. With scoped tokens, `list` requires Secret list permission and `get`
requires Secret get permission. Use `client` with the selected Gateway's admin
token to inspect its downstream TLS candidates. Compare the Secret UID,
`resourceVersion` and leaf serial number between the two processes. A Gateway
may retain an earlier certificate after a rejected update. Check `state`,
`lastUpdateRejected` and `reasons`. A loaded candidate alone cannot establish
which certificate a specific SNI handshake selected. Neither command returns
PEM, private keys or raw Secret data.

`list` searches all namespaces by default. `get NAME` defaults to namespace
`default`. Both filter by Secret namespace. A Secret can appear multiple times
for different owners, listeners or reference indices. An empty page means no
matches on that page in the selected runtime. The default table shows a summary.
Use `-o json` or `-o yaml` for full diagnostic fields, including validity dates,
issuer and DNS names when available.

Both commands return one page of up to `--limit` rows (1–50, default 20).
Pass the suggested `--offset` (0–10000, default 0) to continue. JSON and YAML
include `nextOffset` when another page is available. Each request reads current
state, so concurrent updates can cause skipped or repeated rows.

See the [certificate diagnostics API](infrastructure/secret-management.md#certificate-diagnostics-api) for curl examples, response fields and states.

### route-status - Inspect Route conditions by parent

```bash
edgion-cli -t server route-status httproute checkout -n shop
edgion-cli -t server route-status tlsroute checkout --bare
```

Use this command for HTTPRoute, GRPCRoute, TCPRoute, TLSRoute or UDPRoute. The
namespace defaults to `default`. The token needs `get` permission for the selected
kind. A JSON report identifies the source as `controllerPublishedCache`. Each
parent entry pairs its complete `parentRef` with the reporting `controllerName`
and that writer's condition types, statuses and reasons. For example, two
controllers reporting on the same listener produce two entries.

The second example selects a native cache entry whose source omitted
`metadata.namespace`. Its report shows `"namespace": null`. Use `--bare`
when inspecting such an entry in FileSystem or etcd, and `-n default` for an
explicitly namespaced entry of the same name. These flags are mutually exclusive.

In Kubernetes, FileSystem and etcd modes the command reads the connected
Controller's **published** `status.parents`. It can include observations retained
from other writers or earlier reconciliations. Use it to inspect what the
Controller published, independently of storage write success or Gateway traffic.
The Controller returns the identity and parent conditions, so even a large
processed Route spec consumes none of the 10 MiB report response budget.

| JSON state | Meaning |
| --- | --- |
| `reported` | The cache contains parent entries. A condition of `False` is a successful query result. |
| `noParents` | The Route has status with an empty parent list. |
| `noStatus` | The Route is cached with no status. |
| `notInCache` | The Controller confirmed the Route is absent from its published cache. The source object may still exist. |

These four results exit successfully. Access denial, an unconfirmed 404, an
unavailable Controller, or an invalid response produces a nonzero exit and no JSON report.

### server-info - Inspect the Controller instance

Run `edgion-cli server-info` with the default `center` target. When authorization
is enabled, the token needs the `server-info` permission. The JSON response
includes `data.server_id`, `data.mode` and `data.ready`. A successful query
exits zero even when the Controller reports `ready: false`.

### fleet-sync-status - Check configuration publication across Gateways

With `EDGION_TOKEN` set to a Controller token with the `diagnostics` permission
and `EDGION_GATEWAY_ADMIN_TOKEN` set to the Gateway admin token, run:

```bash
edgion-cli --server http://127.0.0.1:12101 fleet-sync-status \
  --gateway http://127.0.0.1:12001 --gateway http://127.0.0.1:12002 \
  --kind HTTPRoute --kind EdgionBackend
```

Use a separate port-forward to each Gateway pod. The listed addresses and kinds
define the scope of the report. The CLI polls up to eight replicas concurrently
and displays them in input order. If any selected endpoint uses HTTPS and the
CLI relies on an unavailable system CA bundle, it warns once. Use `--ca-cert`
to supply a CA bundle for all selected endpoints. A kind absent from a Gateway's subscriptions
appears as `missing_gateway_kind` when the Controller has a target version.
Exit zero means that every selected kind on
every selected Gateway matched the Controller during sampling. A failed apply,
unreachable replica, missing kind, or changing baseline prevents a successful
result. After a Controller rollover, sample again. An idle Watch can be current
even if no configuration changed recently. The result covers Gateway cache
publication. Test traffic separately to verify listeners and upstream health.

In Kubernetes AllServe mode, point `--server` at the specific Controller
instance whose generation you want to check. Healthy Gateways following another
Controller instance report `generation_mismatch`, even if their resource content
is identical.

Read `target_versions.HTTPRoute` for the Controller target and
`gateways[].kinds.HTTPRoute` for each replica. For example, target 42 with
`status: "behind"` and `observed.applied_version: 40` identifies a lagging
replica. Version numbers are cursors, so the difference does not count missing
routes. If the initial Controller query fails, the command exits without a report.

### diagnostics - Inspect Controller configuration

```bash
edgion-cli diagnostics conflicts
edgion-cli diagnostics unknown-fields
```

Use the default `center` target and a token with the `diagnostics` permission.
Both commands print the Controller's JSON response. `data.conflicts` lists the
winning and shadowed configuration files for each duplicate resource. It is empty
outside FileSystem mode.

For unknown fields, `data.total` counts affected resources and `data.truncated`
indicates whether any resource entries were omitted. Within each entry, `paths`
shows up to 20 paths, followed by `(+N more)` if additional paths were omitted.
Paths longer than 512 bytes are shortened even when `data.truncated` is false.
The report covers EdgionPlugins, EdgionStreamPlugins, typed EdgionConfigData and
LinkSys. Unknown fields stripped during an Admin API write appear in its write
response. See [unknown config field detection](./plugin-config-unknown-fields.md).

A successful query exits with status 0 even when it finds issues. Failed queries
exit with a nonzero status. If an etcd standby returns a leader hint, retry
against the active Controller.

### diff - Compare manifests with persisted configuration

Run `edgion-cli diff -f route.yaml -f plugins.yaml` against the default
`center` target. The token needs read access to each resource. Files and
nonempty YAML documents are compared in input order. Each file and each source
response can contain up to 10 MiB. The command reads individual objects, so
concurrent edits can be reflected between reads.

Exit code **0** means all documents match. **1** means at least one object
would be added or differs. **2** means the comparison failed. A failed
comparison prints a diagnostic on stderr and suppresses the result batch.
Only a Controller-confirmed missing object counts as an addition. An unavailable
resource type, an unmarked 404 (including one from an older Controller), or an
unrecognized response fails the comparison. Supply credentials using a bearer
token. The diff command rejects usernames and passwords in the server URL.

Empty YAML documents are skipped. An explicit top-level `null` or `~` fails
the batch. Scalar mapping keys retain their spelling, including numeric keys,
and duplicate keys are rejected. Integer values below `-9223372036854775808` or
above `18446744073709551615` fail comparison even when an application tag
such as `!Count` leaves the type implicit. Quote large identifiers to preserve
them as strings. This is a structural source comparison. Map order and formatting are ignored,
list order matters, and a missing namespace on a namespaced manifest means
`default`. Cluster-scoped resources must omit the namespace or set it to null.
The comparison ignores top-level `status` and the metadata fields `uid`,
`resourceVersion`, `generation`, `creationTimestamp`, `managedFields`,
`selfLink`, `deletionTimestamp` and `deletionGracePeriodSeconds`. Persisted
backend defaults (for example, a Service port protocol), labels, annotations
and other operator fields participate. Kubernetes admission or apply may
produce a different result from this source comparison.

Each line identifies the document by ordinal. Changed objects list only the
affected categories (`labels`, `annotations`, other `metadata`, or `content`).
The report omits field names and values. An existing Secret returned as a
redacted view cannot be compared. The command exits with code 2 and suppresses
the entire batch. Exclude those Secrets from diff inputs. A confirmed missing
Secret still counts as an addition.

### apply - Apply Configuration

Create or update resources from a YAML file. **Only supported with the center target.**

```bash
edgion-cli apply -f <FILE|DIR> [-f <FILE|DIR> ...] [OPTIONS]
```

**Options:**
- `-f, --file <PATH>`: YAML file or directory path (required and repeatable; processed in command-line order)
- `--dry-run`: Send each document to the Controller for read-only validation. Requires a reachable Controller and, when scoped tokens are used, diagnostics permission. Schema errors, reported unknown fields, business validation errors and request failures produce a nonzero exit code. Unknown-field coverage varies by resource kind.

**Examples:**

```bash
# Apply a single file
edgion-cli apply -f route.yaml

# Apply all YAML files in a directory
edgion-cli apply -f ./configs/

# Apply an ordered batch while reusing one CLI runtime and client
edgion-cli apply -f gateway.yaml -f backend.yaml -f route.yaml

# Dry run
edgion-cli apply -f route.yaml --dry-run
```

### delete - Delete Resources

Delete a specified resource. **Only supported with the center target.**

```bash
edgion-cli delete <KIND> <NAME> [OPTIONS]
edgion-cli delete -f <FILE>
```

**Options:**
- `-n, --namespace <NS>`: Specify namespace
- `-f, --file <PATH>`: Read resources to delete from a YAML file

**Examples:**

```bash
# Delete a specific resource
edgion-cli delete httproute my-route -n default

# Delete from file
edgion-cli delete -f route.yaml
```

### gen-certs - Generate mTLS Certificates

Generate a self-signed certificate bundle for securing the conf_sync gRPC channel with mTLS. This command does not require a running Controller or Gateway.

```bash
edgion-cli gen-certs [OPTIONS]
```

**Options:**

| Option | Description | Default |
|--------|-------------|---------|
| `--output` | Output target: `file` or `k8s` | `file` |
| `--output-dir` | Output directory (for `--output file`) | `certs/grpc/` |
| `--cert-name` | Name for this certificate set; files go into `<output-dir>/<cert-name>/` | `primary` |
| `--ca-days` | CA certificate validity (days) | `3650` |
| `--cert-days` | Server/client certificate validity (days) | `365` |
| `--server-san` | Additional SAN entries (repeatable) | localhost, 127.0.0.1, ::1 included by default |
| `--force` | Overwrite existing certificates | `false` |

**Generated files** (placed under `<output-dir>/<cert-name>/`):

```
<output-dir>/<cert-name>/
├── ca.crt        # CA certificate
├── ca.key        # CA private key (for signing only)
├── server.crt    # Controller server certificate
├── server.key    # Controller server private key
├── client.crt    # Gateway client certificate
└── client.key    # Gateway client private key
```

**Examples:**

```bash
# Generate to default directory
edgion-cli gen-certs --output file

# Custom output directory with force overwrite
edgion-cli gen-certs --output file --output-dir /etc/edgion/certs --force

# Add K8s service FQDN as SAN
edgion-cli gen-certs --output file \
    --server-san edgion-controller.edgion-system.svc.cluster.local

# Generate as K8s Secrets
edgion-cli gen-certs --output k8s
```

After generating certificates, configure mTLS in your YAML config files. See [Control Plane mTLS](infrastructure/mtls.md#control-plane-mtls-conf_sync-grpc) for details.

### gen-token - Generate a Static CLI Token

Generate an `edg_`-prefixed token and its SHA-256 hex digest locally.
Generating a token grants no access. A platform administrator assigns its
permissions in the Controller configuration.

```bash
edgion-cli gen-token
```

**Example output:**

```
Token (use with --token or EDGION_TOKEN):
  edg_<URL-safe base64, 43 chars>

SHA-256 (paste into controller cli_tokens[].token_sha256):
  <64 lowercase hex chars>
```

**Workflow:**

1. Run `edgion-cli gen-token` to mint a token.
2. Add a named `cli_tokens` entry for the job. Set `token_sha256` to the digest
   and list the required verbs and resource kinds in `rbac.allow`.
3. Restart each Controller instance that uses this configuration.
4. Use a secret manager to inject the raw token into the trusted job's
   `EDGION_TOKEN` environment variable. Keep it out of scripts and shell history.

> **Security:** the SHA-256 is computed over the full `edg_`-prefixed token —
> the exact string sent as the `Authorization: Bearer` value. Never store the raw
> token in the controller config; only the SHA-256 digest goes there.

For RBAC configuration, rotation instructions, and all security notes, see
[CLI Token RBAC](federation-rbac.md#cli-token-rbac).

### login - Persist a Token

Save a Bearer token to `~/.edgion/token` so subsequent commands authenticate
without `--token` or `EDGION_TOKEN`. This is token-only — there is no
username/password or OIDC login.

```bash
edgion-cli login --token <TOKEN>
```

`<TOKEN>` may be the local admin token (retrieve it from the
`edgion-admin-credentials` Secret) or an `edg_`-prefixed `cli_tokens` token from
`gen-token`. Retrieve the admin token from Kubernetes with:

```bash
kubectl -n edgion-system get secret edgion-admin-credentials \
  -o jsonpath='{.data.token}' | base64 -d
```

The cached token is used only when neither `--token` nor `EDGION_TOKEN` is set
(see the precedence list under [Global Options](#global-options)).

## Connection Configuration

### Default Connections

Based on the target type, `edgion-cli` uses the following default connections:

| Target | Default Address |
|--------|----------------|
| center | `http://localhost:12101` |
| server | `http://localhost:12101` |
| client | `http://localhost:12001` |

### Custom Connections

Use the `--server` option to specify a server address:

```bash
# Connect to a remote Controller
edgion-cli --server http://controller.example.com:12101 get httproute

# Connect to a remote Gateway
edgion-cli -t client --server http://gateway.example.com:12001 get service
```

## Output Formats

### table (Default)

Displays resource lists in table format:

```
┌──────────────┬───────────┬───────────┐
│ NAME         │ NAMESPACE │ KIND      │
├──────────────┼───────────┼───────────┤
│ my-route     │ default   │ HTTPRoute │
│ api-route    │ prod      │ HTTPRoute │
└──────────────┴───────────┴───────────┘
```

### json

Prints the API response in JSON. Controller Secret views mask values and omit
labels and annotations. Use original manifests for writes. Both dry-run and
apply reject a marked view or literal mask values.

### yaml

Prints the same view in YAML, including Secret redaction.

### wide

Lists include the resource version and labels. Hidden Secret labels appear as
`[redacted]`, including in metadata-only lists. Compare versions for the same
UID to check for updates. A metadata change can also change the version.

## Troubleshooting

### Connection Failure

If the connection fails, `edgion-cli` displays detailed error information and hints:

```
Error: Request to http://localhost:12101/api/v1/namespaced/httproute failed

Connection failed:
  - Is the controller running?
  - Check if the server address is correct
  - Try: curl -v http://localhost:12101/api/v1/namespaced/httproute

Hint: edgion-cli is trying to connect to: http://localhost:12101
      Target: Center (controller)
      Use --server to specify a different address
```

### Common Issues

1. **"apply command only supported for 'center' target"**
   
   The `apply` and `delete` commands can only be used with the `center` target. The `server` and `client` targets support read-only operations only.

2. **Resource not found**
   
   Check that the resource name, namespace, and target point to the correct component.

3. **Connection timeout**
   
   Confirm the target service is running and network connectivity is normal.

## Comparison with kubectl

| Operation | kubectl | edgion-cli |
|-----------|---------|------------|
| Get resources | `kubectl get httproute` | `edgion-cli get httproute` |
| Specify namespace | `kubectl -n prod get httproute` | `edgion-cli get httproute -n prod` |
| Apply config | `kubectl apply -f route.yaml` | `edgion-cli apply -f route.yaml` |
| Delete resource | `kubectl delete httproute my-route` | `edgion-cli delete httproute my-route` |
| Output YAML | `kubectl get httproute -o yaml` | `edgion-cli get httproute -o yaml` |

**Difference:** `edgion-cli` can connect directly to Edgion's Admin API without requiring a Kubernetes cluster, making it suitable for file-system mode deployments.

## Related Documentation

- [Gateway Resource Overview](gateway/overview.md)
- [Monitoring Metrics](observability/metrics.md)
- [Access Log User Guide](observability/access-log.md)
- [Control Plane mTLS](infrastructure/mtls.md)
