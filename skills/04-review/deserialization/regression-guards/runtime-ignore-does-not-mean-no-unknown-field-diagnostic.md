---
knowledge_type: regression-guards
---

# Runtime-ignored fields may still have advisory diagnostics

## Conclusion

Documentation must distinguish serde/runtime behavior from the shared
unknown-field detector. A removed field can be ignored by typed deserialization
and have no compatibility shim while still being reported through Controller
warnings, `UnknownConfigFields`, diagnostics/metrics, and Admin API responses.

`successStatusCodes` is the reference case. It is ignored in favor of
`success.statusCodes`, so runtime falls back to the default "any 2xx" policy.
The resource remains admitted and synced, but the stale field is not silent:
the advisory schema walker reports its exact path. The read-only Admin validate
endpoint exposes the same finding with `ok: false`.

For direct Kubernetes, filesystem, and etcd ingest, the finding can populate
status and diagnostics. Admin writes return the warning from the submitted
document, then persist a typed round-trip that drops the unknown key; later
status and diagnostics do not retain that Admin-submitted finding.

## Core rationale

The schema walker operates on raw input before typed round-tripping removes
unknown keys. Statements such as "the flattened serde struct ignores this
field" describe runtime compatibility only; they do not imply "no warning" or
"no log" once an ingest-side detector exists.

This distinction matters for migration guidance. Operators must know both the
effective fallback behavior and where to find the diagnostic without being
told that apply is rejected when the mechanism is intentionally warn-not-block.

## Call-local YAML preparation

ARCH-091 shares a call-local raw view in
`conf_center/common.rs::parse_resource_content_inner`. The shared
`yaml::document` projects YAML or JSON into a JSON value and checks string
keys recursively. Source-GVK checks borrow the view. Alpha conversion consumes
it after the schema check. Advisory diagnostics consume it after typed decoding
to retain unknown fields. Other paths drop it before typed decoding.

Normal and beta decoding use the original text. If the typed parser
conflates distinct string keys such as `0x10` and `16`, `yaml::resource` retries
only after another temporary document passes the recursive string-key check.
That retry does not replace the initial document check. No view enters a
resource, cache or transport object.

Syntax and duplicate errors returned by the initial projection remain fatal.
For the four advisory kinds, an
unexpected structure or type during projection (for example a complex key in
an ignored extension) permits typed decoding. Successful typed decoding then
skips the unavailable diagnostic view with a location-only warning. A projection
that stops early can leave string-key and integer checks incomplete. See the
[accepted complex-key limitation](../intentional-design/offline-yaml-complex-keys.md). The
standalone API-version validator still parses its own input. The offline
ConfigMap, complex-key and unknown-field seam tests exercise these boundaries.

## Review checklist

- Describe the runtime fallback after the stale field is dropped.
- State that apply remains admitted and `Accepted` is unchanged.
- Name the advisory status/Admin/diagnostic surfaces.
- Distinguish Admin validate's `ok: false` verdict from apply rejection.
- Do not call a field "silent" solely because serde ignores it.

## Reference case

- UFD-05 in [`review knowledge`](../../SKILL.md)
- Integration fixture:
  `EdgionPlugins_edgion-test_uf-fa.yaml`

## Resolution references

- `UFD-05` — 2026-08-22.
