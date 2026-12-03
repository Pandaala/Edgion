---
name: config-data-dependent-lookup
description: Use when evaluating ConfigData requeue fan-out and the cost of owner cleanup.
knowledge_type: intentional-design
---

# EdgionConfigData requeues its registered dependents

The Controller keeps a set of dependent resource keys per EdgionConfigData key.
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
