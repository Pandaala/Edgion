---
name: config-data-dependent-lookup
description: Use when evaluating ConfigData requeue fan-out and the cost of owner cleanup.
knowledge_type: intentional-design
---

# EdgionConfigData requeues its registered dependents

The Controller keeps a set of typed `ResourceRef` owners per EdgionConfigData key.
For ctrl-proc-05 (ARCH-003), this replaced the owner strings that every producer
had to format and the notifier had to split. Dispatch uses `kind_str()` and
`resource_key()` so that a bare owner remains distinct from a namespaced one.
Never apply the target namespace default to the owner. The owner retargeting
test checks isolation across kinds, bare versus default names and reset.
Registration grants no read permission.
`requeue_edgion_config_data_referrers` calls `get_refs` once and queues the
returned keys after releasing the read lock. Target lookup uses a hash lookup
and visits only that target's bucket. An ordinary target deletion retains
incoming references so that recreation can wake the same dependents.
See [ConfigData processing](../../../01-architecture/05-resources/15-edgion-config-data.md#on_change).

The decision for `config-data-owner-reference-cleanup` was to keep this lookup
and notify every registered dependent on target change or deletion. Consumers
can depend on embedded data, access decisions, or reference status. Filtering
notifications by changed fields would require tracking what each consumer uses.

Owner cleanup has a separate, accepted cost. On owner apply or deletion,
`EdgionConfigDataRefManager::clear_refs_from` scans all target buckets under
the write lock and drops empty buckets. Even a first-time owner incurs this
scan. Adding N owners with distinct new targets visits N(N-1)/2 existing
buckets during cleanup. A second index could limit cleanup to the owner's
targets at the cost of storing and maintaining both directions. No deployment
timings were established for this decision. Revisit if initial loading or
repeated owner reconciliation shows material time or lock contention in cleanup.

The Controller tests `owner_retargeting_retires_empty_buckets_and_preserves_shared_dependents`
and `config_data_apply_and_delete_requeue_request_access_policy_dependents`
cover shared-target retention and target recreation. Neither measures cleanup cost.

## Index comparison for ctrl-proc-05

Keep the typed owner buckets for now. The cost depends on how many distinct
targets exist at once. The shared bidirectional manager wins at large target
counts but adds work when many owners share one target. There is no observed
deployment distribution or contention measurement to justify a global switch.

Reproduce with `cargo bench -p edgion-controller --bench config_data_refs`.
The benchmark uses the production managers with synthetic EdgionPlugins owners
and one reference per owner. It verifies exact owner sets after load and update,
and empty results after cleanup. Each manager gets one warm-up and nine timed
samples in alternating order. Initial load clears each owner before adding it.
Update shifts each owner by one target, wrapping around, so a single target
measures unchanged re-registration. Read time includes cloning and dropping one
target's owners, averaged over 32 passes. It excludes workqueue dispatch.

### Local measurements

Apple M4, rustc 1.99.1, synthetic single-thread runs under concurrent host load.
Only the Controller package used the optimization overrides below. Values
are medians, not production latency estimates or an automatic switch threshold.

```sh
cargo bench -p edgion-controller --bench config_data_refs --profile dev --config 'profile.dev.package.edgion-controller.opt-level=2' --config 'profile.dev.package.edgion-controller.debug=0'
```

| Owners / targets | Index | Load (ms) | Update (ms) | Read one target (ns) | Clear all owners individually (ms) |
|---|---|---:|---:|---:|---:|
| 16 / 16 | Buckets | 0.009 | 0.014 | 149 | 0.008 |
| 16 / 16 | Paired | 0.019 | 0.020 | 151 | 0.008 |
| 256 / 256 | Buckets | 1.537 | 3.062 | 154 | 1.480 |
| 256 / 256 | Paired | 0.311 | 0.324 | 155 | 0.174 |
| 2048 / 2048 | Buckets | 138.815 | 386.406 | 292 | 134.819 |
| 2048 / 2048 | Paired | 3.770 | 3.059 | 257 | 1.452 |
| 2048 / 1 | Buckets | 0.474 | 0.515 | 110433 | 0.113 |
| 2048 / 1 | Paired | 1.778 | 2.779 | 146617 | 1.084 |

### Decision boundaries

Both managers use one lock each. The paired implementation adds one reverse
map entry and set per owner plus one owned target key per edge. It formats
owner keys and returns removed keys even when the caller discards them.
`ResourceRef::key()` encodes absent and explicitly empty namespaces identically.
The typed set distinguishes them. The benchmark uses valid namespaced owners
and no tracing subscriber. Switching directly would also introduce the shared
manager's per-owner cleanup log. Keep reference contents and resolved data
out of observability.

Before changing topology, measure actual target counts, keys visited, allocations,
lock hold time, scheduled keys and queue drain under representative churn. Check
multi-target owners, reset, retargeting and target recreation. Preserve typed
owner identity, notification order and existing logging volume. Listener
arbitration, attachment counts, delegation and conflict ownership have their
own semantics and are outside this comparison.
