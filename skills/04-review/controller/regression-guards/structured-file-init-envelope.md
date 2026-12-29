---
name: structured-file-init-envelope
description: Use when reviewing FileSystem initialization kind detection, YAML/JSON envelopes, or scan dispatch.
knowledge_type: regression-guards
---

# File initialization selects the structured root kind

## Conclusion and scope

FileSystemWatcher::prime uses the Resources envelope helper followed by
ResourceKind::from_kind_name. Quoted YAML root keys, flow mappings, and JSON
field order must not redirect or suppress an otherwise valid resource's
initialization event. Nested kind fields do not classify the containing resource.
The same path runs when a new watcher generation is created on reload.

This is classification, not typed acceptance. Filename identity owns PathRegistry
keys; the resource controller still checks content identity, supported source
versions and the typed schema. Runtime PollWatcher events continue to dispatch
by filename. Kubernetes watches are outside this correction.

## Rationale and evidence

ARCH-047 found that ResourceKind::from_content searched the whole document with
JSON/YAML regexes. A quoted YAML root key could be missed, while a nested JSON
Service kind preceding the HTTPRoute root kind selected the wrong channel.
Empty Init/InitDone still made the intended kind ready, so downstream validation
could not recover the missing InitApply.

The lexical method is removed. `resource/meta/envelope.rs` already owns structured
extraction for Admin, CLI and FS storage. The watcher now consumes that owner;
there is no additional scanner or generic dispatch mechanism. See
[FS architecture](../../../01-architecture/01-controller/03-config-center/01-file-system.md)
and [resource envelope ownership](../../../01-architecture/00-common/03-resource-system.md#untyped-resource-envelope).

## Large resource documents

YAML-01 found that a compact, single-group `EdgionConfigData` with 250,000 bare
IPv4 addresses in `spec.data.config.items[].cidrs` exceeded serde-saphyr 2.2's
250,000-node default. The envelope returned None before registration. Neither
typed loading nor reliable dispatch could recover the file. CLI diff rejected
the local manifest before its source GET. A missing deny-only list can leave
the [existing ACL default](../../ip-restriction/regression-guards/deny-allow-default-algorithm-extracted-to-evaluate-ip-access.md)
in effect.

The correction shares `yaml::resource_options` across `document` and `resource`,
including typed header and advisory fallbacks and string-key duplicate checks.
The node ceiling now matches the existing one-million-event ceiling. Collection
ends consume events too. This permits more transient allocation for flat lists
without raising depth, alias or scalar byte limits. Process and credential
readers keep their original budget. File initialization uses
`try_extract_resource_metadata` to report a budget failure once per rejected
file per scan, with its path and a fixed message. It never logs the parser
error or retries a budget failure.

Source GET and CLI byte limits remain independent. A million addresses require
[separate named lists](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/ip-restriction.md#split-large-ip-lists)
with independent updates. Recheck admission across these readers if parser
defaults, source limits, or manifest fallbacks change.

## Alternatives and limits

Direct reuse materializes a transient Value during each cold scan lookup and
releases it before returning. No opaque tree is retained or cloned into the
snapshot. A lightweight visitor could reduce transient allocations, but would
need to preserve YAML aliases/tags, non-string values, duplicate-key handling and
the shared YAML/JSON policy. No measured scan cost justifies that additional semantic owner.
Reconsider only with profiling and review of the shared envelope boundary.

The existing helper requires metadata presence, not object shape. It uses
`yaml::document` for both formats so duplicate string keys cannot be hidden by a
second JSON parse. Unexpected type or structure errors, such as a complex YAML
key in an unused extension, allow a typed header read. That fallback can miss
duplicate string keys or reject distinct keys and skip dispatch. See the
[accepted offline YAML limitation](../../deserialization/intentional-design/offline-yaml-complex-keys.md).
Missing/non-string kind fields
remain absent; unknown kind names fail mapping. Malformed documents and missing
metadata now stop at scan admission, before typed processing. This does not
promise status sidecars for files rejected before dispatch. Existing aliases and
case-insensitive name mapping are retained, without relaxing typed source checks.

## Verification and re-evaluation

The mirrored watcher unit tests drive real tempfile prime/dispatch channels:
`structured_root_kind_controls_init_channel`,
`invalid_init_envelopes_do_not_register_or_dispatch`, and
`repaired_structured_envelope_reloads_with_filename_collision_identity`.
They cover exact InitApply channel/content, empty alternate channels, pre-dispatch silence,
filename-owned collisions, repaired/repeated generations and snapshot release.
Existing phase, replay, document-release, typed-identity/API-version and
single-worker tests remain required. Envelope tests characterize metadata shape,
non-string kind, YAML aliases/tags, rejection of duplicate YAML and JSON keys,
and identity extraction with unrelated complex keys.

For YAML-01, `diff_reads_and_compares_a_large_ip_list` passed with one mock
source GET and an equal comparison. The Resources YAML and envelope tests passed,
including the budget isolation checks. The watcher tests
`large_ip_list_reaches_the_sync_snapshot_on_startup_and_reload` and
`over_budget_init_file_is_skipped_with_a_value_free_diagnostic` passed in the
97-test Controller selection. They cover the serialized List snapshot, shared
deny evaluator and file-level log boundary.

Fresh check results are recorded in the implementation record after execution;
these unit tests do not establish live Kubernetes or end-to-end gateway behavior.
Re-evaluate when envelope parsing, scan admission, filename identity, init phases
or parser dependencies change.

## Resolution references

- ARCH-047: structured resource-kind extraction; replaces lexical cold-scan
  classification with the existing Resources envelope owner.
- YAML-01: bounded resource parsing and file-level budget diagnostics.
