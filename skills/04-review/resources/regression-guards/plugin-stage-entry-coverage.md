---
name: plugin-stage-entry-coverage
description: Use when reviewing HTTP plugin alias tests or changes to concrete plugin stage entries.
knowledge_type: regression-guards
---

# Plugin alias coverage on concrete stage entries

## Conclusion and scope

Exercise request alias serialization and validation on the type used by
`EdgionPluginsSpec.request_plugins`. The optional `alias` identifies an entry
within its stage. A missing alias is omitted from serialized output.

## Rationale and evidence

In `edgion-resources/src/resources/edgion_plugins/`, `mod.rs` selects
`RequestFilterEntry` and `validate.rs` calls the stage entry's `validate_alias`,
which delegates to `validate_alias_str` in `entry.rs`. Tests previously used a
separate public wrapper, so changes to the production field's serde attributes
could escape those assertions. The wrapper and both exports were removed.
Stream lists use `StreamPluginEntry` and `TlsRoutePluginEntry` independently.

## Verification and re-evaluation

All six tests in `cargo test -p edgion-resources --lib alias_validation_tests`
passed before and after removal, covering Cors YAML to JSON, omitted aliases
and name validation. A separate before/after probe produced byte-identical
JSON for a Cors request, a ConnectionLimit stream entry and a disabled
IpRestriction TLS route entry. These samples do not cover every variant or
stage-wide uniqueness. Recheck the selected types when stage lists or their
decoding change.

## Resolution references

- res-04 (`remove-unused-generic-plugin-entry`), fixed by moving alias coverage
  to the production request entry and removing the unused Rust API.
