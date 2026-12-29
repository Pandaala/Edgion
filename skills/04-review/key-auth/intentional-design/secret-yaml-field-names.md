---
name: secret-yaml-field-names
description: Use when reviewing numeric-looking field names in KeyAuth Secret keys.yaml entries.
knowledge_type: intentional-design
---

# Numeric-looking field names in KeyAuth Secrets

## Conclusion and scope

The maintainer accepted a known parsing limitation in KeyAuth's embedded
`keys.yaml` on 2026-12-29. Keep the typed string list reader for now. Ordinary
descriptive field names in the KeyAuth examples and fixtures avoid this case.
No deployment frequency data was available. The decision applies only to
field names within one entry and leaves other YAML consumers unchanged.

## Rationale and evidence

In the Controller's `handlers/plugins/resolve_credential/key_auth.rs`,
`resolve_group` calls `edgion_resources::yaml::from_str` for
`Vec<HashMap<String, String>>` before extracting `keyField` or filtering
`upstreamHeaderFields`. With serde-saphyr 2.2.0, plain names `0x10` and `16`
compare as the same integer. One such pair rejects the entire Secret's list,
even if neither field would be forwarded. Conversely, `16` and `'16'` can
reach the string map as the same name and the later value replaces the first.

`resolve_entry` [clears resolved_keys before rebuilding](../../deserialization/regression-guards/plugin-auth-resolved-credentials-clear-before-resolve.md).
Other Secrets still contribute keys. After sync, Gateway `KeyAuth::run_request`
returns 401 for a presented key missing from the rebuilt lookup. The
[first-wins policy](../mandatory-design/dup-key-first-wins.md) governs repeated
API key values across entries and groups, independently of field-name parsing.

## Alternatives and limits

Quote both distinct numeric-looking names or use descriptive names. A separate
typed duplicate check would add maintenance for an uncommon configuration.
`yaml::resource` raises the parser budget and only retries on a duplicate error.
`yaml::document_list` infers JSON value types where KeyAuth needs strings.

## Verification and re-evaluation

At `50379b9cb` a local two-entry typed decoder probe reproduced both cases.
Quoting both distinct names preserved both entries and fields. Repeating plain
`16` failed. Numeric-looking values under descriptive names succeeded.
The 401 outcome follows from code inspection. No live request was tested.
Revisit if a real integration needs such names, a parser upgrade changes
duplicate handling, or a shared typed reader preserves credential limits and
scalar spellings with string-name validation.

## Resolution references

- YAML-02 (P2, 2026-12-29) — accepted risk, no code change.
