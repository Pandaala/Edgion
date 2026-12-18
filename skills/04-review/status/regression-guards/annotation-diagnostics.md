---
name: annotation-diagnostics
description: Review registration, resource scope, value fallback and recovery for Edgion metadata annotations.
knowledge_type: regression-guards
---

# Advisory Edgion annotation diagnostics

## Conclusion and scope

For res-06, a misspelled key or an invalid mirror limit could leave an
otherwise accepted HTTPRoute running with defaults and no visible explanation
in status. The existing unknown-field walk examines selected resource specs.
Metadata annotations are an open map outside that walk.

The [registry](../../../../edgion-resources/src/constants/annotations.rs)
generates constants and scope from the same declaration. It checks only the
exact Edgion domain, exempts internal and test keys and recognizes the log
label prefix on TLSRoute and EdgionTls. An option or label with the same domain
does not automatically become an annotation.

Each fixed operator declaration generates `ReadAnnotation` implementations only
for its listed owner types. A typed read such as `gateway.annotation(key::ENABLE_HTTP2)`
borrows the existing string without a registry scan. The reader supplies no
reference permission or value validation. Those decisions stay with the existing
consumer. The CI and integration guard also checks literal reuse and direct
`get` or `contains_key` calls using operator constant names. It cannot prove
coverage of aliases, bulk lookups or map-only parsers.

## Rationale and evidence

`annotation_issues` shares strict boolean parsing for raw-path forwarding
and retry opt-in and `MirrorTuning::apply_annotation` for HTTPRoute mirror
values. Invalid inputs preserve the existing defaults and valid siblings.
Other keys keep their individual grammar and failure policy.
The [status helper](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/annotation_status.rs)
reports up to ten sorted keys and an omitted count, without values. It updates
Gateway conditions and owned Route or EdgionTls parents, preserving foreign
entries and yielding to other conditions at capacity. Correction removes
`InvalidAnnotation` even if generation is unchanged.

## Alternatives and limits

The [carrier rules](../../../00-design-rules.md) and
[mirror schema decision](../../request-mirror/intentional-design/mirror-tuning-annotations-vendored-crd-prune.md)
still apply. This change retains annotations and their object-level scope.
It introduces no new policy resource, ownership boundary or per-rule override.
Revisit those separately if independent administration or rule targeting is required.
Service keys are registered but Service status is outside this check. No parent
is synthesized for diagnostics. CI checks production Rust literals, so review
generated or assembled keys and scope changes explicitly.

## Verification and re-evaluation

The original registry guard, four Python tests, 44 targeted resource tests and three
Controller status tests passed. The latter covered metadata-only recovery,
foreign parent preservation and condition capacity.
In FileSystem mode, `ObservedGenHighFreq` observed a Gateway typo and recovery.
A separate HTTPRoute check at generation 1 reported both an invalid mirror
byte limit and a mixed-case retry flag, then cleared the warning after correction.
These checks did not exercise a live Kubernetes API server. Recheck the
Controller annotation status tests, ownership and limits when adding a new
resource or changing the Gateway API version.

The typed reader follow-up passed five guard tests, 94 focused resource tests
and the compile-fail test for reading a Gateway-only key on HTTPRoute.
An unregistered fixture stopped targeted, aggregate and Kubernetes runners
before any build or cluster access in an isolated test directory.

## Resolution references

- res-06 (P3) — annotation diagnostics and registration with existing carriers retained.
