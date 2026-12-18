---
name: status-seed-must-preserve-ingest-sidecars
description: Review Controller resource status registration, seeding and projection without reconstructing resources.
knowledge_type: regression-guards
---

# Status seeding must preserve ingest-only sidecars

## Conclusion and scope

Every Controller resource processed by ResourceProcessor must implement
ResourceStatus. Register the type once in the appropriate status_pipeline.rs
group. A missing implementation fails to compile. The compiler cannot tell
whether the selected group is correct. Native parent and ancestor ownership
and semantic comparison remain separate protocol decisions in status_ownership
and status_diff.

FileSystem and etcd pass persisted JSON to seed_existing_status before parsing.
Decode only the status field. Preserve metadata precision and spec state,
including unknown_fields on EdgionPlugins, EdgionStreamPlugins, EdgionConfigData
and LinkSys. Invalid JSON, JSON null, recognized ErrorStatus documents and
typed decoding errors leave the resource untouched during seeding. Service
has status without a local projection and must never restore a rejected
sidecar as complete history.

For partitioned resources, `ControllerStatus<T>` can decode valid JSON such as
`{"controllers":false}` as `Opaque`. This successful decode replaces the
previous status. FileSystem and etcd clear both opaque values and imported
controller envelopes before handler validation so only locally computed
observations can populate `spec.currentStatus`. Clearing working status
does not authorize deletion of the persisted document.

## Rationale and evidence

UFD-03 (2026-08-22) protected diagnostics by copying and restoring those four
vectors around a whole-object serde round trip. Losing them left RawStore
metrics intact while handler warnings and UnknownConfigFields disappeared.
The old workaround is retired. ctrl-proc-06 removed independent downcast lists
whose replacement fallback returned success for unregistered types. Typed
assignment now preserves skipped fields and subsecond policy arbitration inputs
without per-type copies. No existing missing registration was established.

The [status lifecycle](../../../01-architecture/01-controller/10-status-management.md)
still captures local status before restoring complete history. Route filtering
follows the handler-authored identity. TLS and policy handlers filter their
own projections. Policy admission uses local ancestors before restoration.
Policy notifications compare the previous and newly published generation
after cache mutation. GatewayClass requeues the raw and published key union on
leadership changes, including classes that only report status.

## Alternatives and limits

Do not serialize diagnostic state for seeding, infer local ownership from
incoming currentStatus, or default every unknown resource to no status.
Keep the Kubernetes raw snapshot for ownership and persistence checks.
See [foreign status preservation](../../status/mandatory-design/foreign-status-entry-preservation.md)
and [error sidecar cleanup](../../status/regression-guards/native-status-sidecar-cleanup.md).

## Verification and re-evaluation

Recheck when adding a resource, changing status serialization or projection,
or moving publication hooks. Cover seed_existing_status_preserves_all_unknown_field_sidecars,
seed_existing_status_changes_only_typed_route_status,
native_status_seed_distinguishes_invalid_json_from_opaque_observations,
service_seeds_load_balancer_without_restoring_rejected_sidecars and the
status_pipeline tests. Also verify the actual raw-version Kubernetes patch
and preservation of foreign parents. The original ctrl-proc-06 Controller
library run passed 2,190 tests with 8 ignored before the opaque seed test
and the overfull policy scenario were added. Local tests do not establish
live cluster conformance.
