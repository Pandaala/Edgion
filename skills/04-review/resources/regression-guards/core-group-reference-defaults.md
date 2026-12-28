---
name: core-group-reference-defaults
description: Review group defaulting, literal core and the boundary between native and custom reference fields.
knowledge_type: regression-guards
---

# Core API group defaults and custom reference aliases

## Conclusion and scope

Choose the [field profile](../../../01-architecture/00-common/06-resource-reference-contract.md#finite-custom-convenience-manifest)
before interpreting the group. Only listed custom core targets accept lowercase
`core` as an alias for the empty group. The same Secret wire type also serves
native Gateway, EdgionTls and EdgionAcme fields that reject the alias.
The [operator table](../../../../docs/en/ops-guide/infrastructure/reference-grant.md#reference-defaults)
and its Chinese counterpart describe both the defaults and the finite list.

## Rationale and evidence

The LinkSys credential documentation omitted an accepted value. Three separate
tests for the same spelling in `OwnedTarget::prepare_in_namespace`,
`PolicyTargetRef::canonical_group` and EdgionBackend's
`secret_ref_validation_errors` could drift apart. All three now call
`common::is_core_api_group`. Only the custom Secret, CA and credential profiles
normalize Secret/ConfigMap targets in the shared preparer. The policy classifier
still requires the exact `edgion.io` group for EdgionBackend. The alias changes
neither kind selection nor authority. `GrantQuery::matches` compares exact
groups, so a Secret authorized by a Grant still needs `to.group: ""`.

## Verification and re-evaluation

The Resources library filters `resources::refs::`, `resources::edgion_backend::`
and `resources::edgion_backend_traffic_policy::` passed 216 tests. They cover
LinkSys Secret normalization, health ConfigMap material, credential validation,
policy keys, strict TLS and ACME fields, native routes and exact Grant matching.
See the [native Service guard](../../routing/regression-guards/shared-service-backend-ref-predicate.md)
and [Grant lifecycle tests](../../handler-requeue/regression-guards/reference-grant-dependency-before-authorization.md).
Recheck the owner, kind, namespace, Grant identity and both operator tables when
adding a profile or changing the group grammar.

## Resolution references

- `resource-reference-contract-follow-ups` (a, c) — clarified operator guidance
  and consolidated existing alias behavior.
