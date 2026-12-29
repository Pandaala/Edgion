---
name: handwritten-crd-status-schemas
description: When to reconsider generating shared status fragments across Edgion CRDs.
knowledge_type: intentional-design
---

# Handwritten CRD status schemas

## Conclusion and scope

Keep the status schemas in the standalone manifests under `config/crd/edgion-crd/`
handwritten. Review changes to shared fields across all consumers. The
[status ownership rules](../../../01-architecture/01-controller/10-status-management.md)
still distinguish native, per-controller, per-parent and per-ancestor status.

## Rationale and evidence

EdgionPlugins, EdgionStreamPlugins, EdgionBackend and LinkSys share the
`ControllerStatus<T>` envelope in `edgion-resources/src/resources/common/controller_status.rs`.
The Controller's `status_observation::project_status` and `merge_status` select
and replace one observation by `controllerName` within the 32-entry limit.
Only the two plugin CRDs have identical parsed `controllers` schemas.
EdgionBackend requires five condition fields and limits `message` to 1024
characters. LinkSys includes local credential lifecycle fields.

## Alternatives and limits

Manual synchronization can miss a constraint. A generator with a freshness
check would reduce that risk but would require maintaining a target inventory
and distinguishing shared fragments from resource-specific fields. Shared
edits have been rare enough to retain the existing review and test workflow.

## Verification and re-evaluation

Of 44 first-parent commits touching the custom CRDs from 2026-09-26 through
`a3a847471`, none changed the shared condition item or controller envelope.
The earlier controller key change in `bee2cb479` touched all four manifests.
The local `crd_coverage` and `flat_status_envelope` runs passed 35 and 5 tests.
The [field checks](../regression-guards/fixed-crd-field-coverage.md) and
controller map assertions cover property names, keys and selected bounds.
They do not prove full constraint parity or live Kubernetes admission.
Revisit generation if shared edits recur, drift escapes review, or more
resources adopt identical fragments.

## Resolution references

- `crd-shared-schema-fragments` (2026-12-29) — the user closed the generation
  proposal after reviewing the maintenance cost. The duplication remains.
