---
name: wasm-plugin-runtime-isolation
description: Review configured Wasm plugin ownership, mutable state isolation, and removal of global runtime-key sharing.
knowledge_type: regression-guards
---

# Wasm runtime isolation follows configured plugin instances

## Conclusion and scope

One deployment serves the views of a single plugin entry. WasmArtifact slots share verified compiled code. Keep mutable guest state, callout grants, tick work and pools private to an entry. A matching digest alone never authorizes use. Check the current slot and read scope on selection and preserve pinned requests on withdrawal.

## Historical correction

`contract-01` (2026-07-18) corrected a source-only cache that let one plugin's
`instance_pool_size`, `timeout_ms`, `vmConfig`, and `pluginConfig` contaminate
another. Its fix added those fields to `runtime_cache_key`; callout fields remained
in a separate aggregate. That key implementation is superseded by instance
ownership. The enduring outcome is isolation of configuration and mutable runtime
state, not a requirement to retain a global cache or a particular key digest.

## Verification and re-evaluation

On 2026-09-23, `cargo test -p edgion-gateway --lib wasm -- --test-threads=4`
passed all 226 tests, and the `plugins::runtime::task_scope` test passed.
Workspace check and Clippy passed. Independent read-only review returned LGTM.
Coverage includes distinct instances not sharing pools/data/grants, repeated
loads reusing one runtime's entry, configuration replacement isolating generations,
and destruction stopping background work without invalidating request leases.
Read-only review also confirmed common plugin views retain their shared Arc.
Historical tests of key digests do not
verify this replacement design.

Live verification on the same date passed `WasmRuntimeOwnership` (initial grants,
swapped grants, restored configuration, and cleanup), all nine static
`EdgionPlugins/Wasm` tests, and the mandatory cache-residue gate. The latter wiped
35 resources without errors and reported no leaks. Both suites used one shared
Controller/Gateway topology. Formatting, agent-doc, SSA-force, metrics inventory,
Pingora source, Gateway API transform, and Gateway no-tracing checks passed; the
integration runner's English-only, type-purity, and shell preflights also passed.

Re-evaluate if mutable state is shared across instances, a compiled-artifact cache
is introduced, or the common entry cache changes its resource/stage identity.

## Resolution references

- `contract-01`: historical source-only runtime aliasing correction.
- `wasm-tick-callout-grant-eviction-race`: replacement of cross-plugin mutable
  runtime sharing with user-approved plugin instance ownership.

## Resource-backed candidates

On withdrawal (V2), close the slot publication gate before releasing its compiled
module. An IP decision can hold an old ConfigData snapshot across asynchronous
filters without using Wasm. Keep `withdrawn_artifact_releases_capacity_despite_old_config_snapshot`
paired with `ordered_guest_reuse_isolation_and_delayed_acquire_after_retirement`:
only the latter needs a live guest and its artifact reservation through drain.

For artifactRefs, only immutable compiled code is shared. Check owner incarnation, request slot, effective guest settings, read scope and current artifact identity on reuse. Verify policy masking and last-good retention cannot revive removed permissions. Exercise the two-version rollout in WasmRuntimeOwnership and the artifact lifetime tests before changing this boundary.
