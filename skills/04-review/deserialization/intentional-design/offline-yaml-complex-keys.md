---
name: offline-yaml-complex-keys
description: Review string-key and integer checks when offline YAML diagnostics cannot represent a complex key.
knowledge_type: intentional-design
---

# Offline YAML fallback with complex mapping keys

## Conclusion and scope

YAML-03 is an accepted correctness risk. On 2026-12-29 the maintainer chose
operator guidance only. The parser remains unchanged. The decision covers
ignored extensions with non-JSON mapping keys in direct FileSystem and etcd
inputs. It does not relax validation for ordinary manifests or Admin requests.
See the [operator guidance](../../../../docs/en/ops-guide/plugin-config-unknown-fields.md#yaml-written-directly-to-files-or-etcd).

## Rationale and evidence

In Resources, `yaml/manifest.rs::decode` returns on a complex key before
`ManifestVisitor` finishes checking string keys and before `check_integer_range`
can run. [File initialization](../../controller/regression-guards/structured-file-init-envelope.md)
can retry with a typed header. Controller `parse_resource_content_inner` can
retry with a typed EdgionPlugins, EdgionStreamPlugins, EdgionConfigData or LinkSys
and [skip the advisory check](../regression-guards/runtime-ignore-does-not-mean-no-unknown-field-diagnostic.md).
The typed parser uses different key equality. Its duplicate retry in
`yaml::resource` requires the same failed `document` projection to succeed.

## Alternatives and limits

Keeping the fallback preserves otherwise readable resources and avoids adding
a second validation path for uncommon input. Rejecting every failed projection
would discard those resources. Independent validation would need to preserve
scalar spelling, aliases, tags and parser budgets. The remaining cost is lost
annotations, skipped resources or rounded data in the cache and sync payload.
No request-time Misc consumer was identified. Admin `validate_kind` requires
`yaml::document` before typed decoding. It rejects the complex key with HTTP 400.

## Verification and re-evaluation

At `50379b9cb`, a local probe called `extract_resource_metadata` and
`parse_resource_content_offline` on four inputs without an extension, with a
`? [a, b]` extension before metadata and with it last. In EdgionPlugins,
`{1_6: first, '1_6': second}` retained only the second annotation with the
extension first, and failed otherwise. Distinct `1_6` and `16` survived only
without the extension. For EdgionConfigData Misc, plain `spec.data.config.id`
`18446744073709551617` failed without the extension and rounded to 2^64 in
both extension orders. The quoted identifier survived all three cases.
These checks exercised the parsers, not live storage or sync.

Revisit on parser or fallback changes, evidence of affected deployments,
or introduction of a request-time consumer that depends on exact Misc values.

## Resolution references

- YAML-03, 2026-12-29, accepted risk with documentation only.
