---
name: cli-controller-diagnostics
description: Review Controller diagnostic report selection, authentication, output and exit status in the CLI.
knowledge_type: regression-guards
---

# Controller diagnostics in the CLI

For common-05, the CLI gained read-only access to the Controller's existing file conflict
and unknown-field reports. The CLI uses the center target and its normal authenticated
HTTP client. A successful query prints the API envelope, including empty conflict lists
and the unknown-field report's total and truncation flag. Findings are query results.
An unsuccessful query must exit nonzero without printing a report on stdout.
Validate the selected report's required fields and preserve additional fields.
Strip the request URL from response-body errors. A standby's HTTP 409 can
identify the leader by host and port or an explicitly supplied HTTP(S) origin
for a manual retry. Closing the output pipe
early ends a successful query quietly. For unknown fields, `truncated` describes
the resource list; each resource's paths have independent display limits.

For the common-05 server inspection follow-up, the resource-list HTTP 5xx hint
must name a working command. The top-level `server-info` command uses the default
center target and the Controller's separate `server-info` permission. A valid
response reports the instance ID, mode and readiness, including an empty ID and
`ready: false` during initialization. Query failures exit nonzero with empty
stdout. The CLI process tests cover the endpoint, authentication and both readiness states.

The Controller owns the findings in `api/diagnostics_handlers.rs`. Recheck the CLI
mapping and its [command-line tests](../../../../edgion-cli/tests/diagnostics.rs) if
the routes, response envelope or truncation contract change.

YAML-04 covers range checks before each source GET. Application tags such
as `!Count` still allow integer inference and the parser can fall back to a
rounded float. Check overflowing integer spellings even with these tags.
Preserve mapping keys, explicit strings and floats. Recheck tag resolution
and the zero-read overflow test when upgrading the YAML parser.

For the common-05 source comparison (`cli-config-diff`), the center resource GET
normally returns the persisted document. For a [redacted Secret](controller-secret-views.md),
validate identity and fail the whole batch with exit 2 before comparing. A
confirmed missing Secret still counts as added. For full documents validate identity and compare the
structured content before rendering only document ordinals and fixed categories.
Rendering arbitrary paths can expose credentials in keys and annotations. A
failed read or parse must suppress the batch and exit 2, distinct from a completed
comparison with differences (1) or equality (0). Recheck the
[CLI process tests](../../../../edgion-cli/tests/config_diff.rs) if the source GET,
normalization, output, or failure contract changes. Only a confirmed named-object
absence carries the source GET's missing-object header. Kubernetes discovery
failure or a generic upstream 404 must never acquire that header. Match string
keys and round-trip decimals across the YAML source and JSON response, reject
duplicate keys and explicit null documents, and keep missing-token guidance
distinct from Controller initialization.

The common-05 fleet inspection (`cli-fleet-sync-status`) brackets direct Gateway
reads with Controller version samples. Compare only declared kinds and distinct
replicas with fresh, successful observations of the same generation. A backend
withdrawal may advance the cache cursor while discarding configuration, and a
generic batch can publish a valid prefix before failure. Neither cursor equality
nor readiness can substitute for complete batch publication. Recheck the
[inspection contract](../../../01-architecture/03-controller-gateway-link/03-fleet-sync-status.md)
if Watch recovery, serving generations or cache publication changes.

The CLI [process tests](../../../../edgion-cli/tests/fleet_sync_status.rs)
exercise the comparison and isolated credentials with controlled peer responses.
The unreachable-peer case holds a bound TCP socket without listening until the
CLI exits so another parallel test cannot claim the port and return an HTTP response.
Regression cases include padded credentials and four slow healthy replicas
whose serial latency would exceed the sampling window. Gateway inspection lists
only subscribed kinds, echoes validated challenges verbatim and sets `no-store`
on extraction and authentication failures as well as successful reports.
Live verification with a filesystem Controller and two Gateway processes
observed both caches advance after a Service create. After stopping one Gateway,
the CLI reported the surviving replica as converged, the stopped replica as
unavailable, and returned a nonzero exit code.

For common-05 (`cli-route-status`), the named ConfigServer route-status GET supplies the
connected Controller's published top-level [Route status](../../../01-architecture/01-controller/10-status-management.md) in all three storage
modes. FileSystem and etcd seed the processor from separate status storage;
Kubernetes supplies observed status with the object. The processor restores
complete status before publication. Each parent reference, writer and condition
must stay together, including retained foreign history. Gateway decisions use
the separate [current-status projection](../../status/regression-guards/canonical-parent-status-ownership.md).
The route-status GET uses the same per-kind get permission and published cache as
the resource GET. It serializes only the route identity, parent reference, writer
and condition type/status/reason under the response cap. A large TLSRoute
`resolvedListeners` expansion can exceed 10 MiB while the status fits. Bare native
identities (FileSystem/etcd TLSRoute or directly stored etcd HTTPRoute) need exact
absent-namespace matching, including when `default/name` and `name` coexist.
The CLI selects the latter with `--bare`. Omitting a namespace on the ordinary
resource GET performs a name-only lookup, which is unsuitable for this projection.
The named GET marks a confirmed cache miss. Empty status, an empty parent list,
access denial and unmarked HTTP errors remain distinguishable. Recheck the
[CLI process tests](../../../../edgion-cli/tests/route_status.rs) if the named
cache GET envelope, publication filter or parent identity changes. The CLI
process tests and the Kubernetes and native processor projection tests passed.
A FileSystem Controller run returned both the local entry and a foreign
condition seeded from a status sidecar, and reported a confirmed cache miss
for a second name. Follow-up FileSystem verification selected three different
writers on same-name bare, default and shop TLSRoutes. For a TLSRoute whose
ordinary GET was 13,121,237 bytes, the CLI printed a 531-byte report with one
parent. Kubernetes and etcd were traced to the shared publication
path without starting live clusters.

The [CLI configuration views decision](../intentional-design/cli-configuration-views.md)
records the vocabulary for selecting source and cache data.
