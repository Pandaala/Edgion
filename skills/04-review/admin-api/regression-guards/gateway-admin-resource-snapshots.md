---
name: gateway-admin-resource-snapshots
description: Review Gateway configclient resource ownership, lock scope and serialization during cache replacement.
knowledge_type: regression-guards
---

# Gateway admin resource snapshots

## Conclusion and scope

Gateway `/configclient` list and named GET share `list_client_resources` in
`edgion-gateway/src/api/mod.rs`. Capture one kind's resource handles under a
single read lock. Serialize the referenced resources after releasing the lock,
on the caller's thread inside the [admin redaction scope](../mandatory-design/gateway-admin-configclient-redaction.md).

## Rationale and evidence

`ClientCache::list_json_dyn` in `edgion-gateway/src/conf_sync/cache_client/cache.rs`
previously used `list_owned`, cloning every resource under the lock and discarding
the sync version. This also copied resolved material before field redaction.
`CacheData::reset` and `insert` publish new `Arc<T>` values. Collecting the existing
handles keeps the captured objects alive across replacement without cloning their
payloads. Typed readers still use `list_owned` for owned values and their version.

## Alternatives and limits

Serializing directly from the locked iterator would delay writers. The snapshot
retains handles and still builds JSON for the entire kind, even for named reads.
It preserves cache iteration order within that read, skips serialization failures
and leaves name, namespace and cluster-scope matching to the existing API code.

## Verification and re-evaluation

The Gateway library test `json_listing_keeps_the_snapshot_without_cloning_resources`
measured three resource clones before the fix and zero after it. Its serializer
acquires the write lock, clears the cache on the first item and fails one item.
The remaining results matched the original iteration order.
`cargo test -p edgion-gateway --lib api::` passed all 29 tests, including TLS
and AI credential redaction, inactive resource visibility, named GET misses
and unguarded serialization of the original TLS fields.

Recheck if cache updates mutate published values in place, serialization changes
threads, or named reads stop sharing the guarded list. Clone counts do not measure
end-to-end latency or peak memory.

## Resolution references

- IMPROVE-GATEWAY-03 (confirmed, fixed) — avoid intermediate owned resources in Gateway admin JSON reads.
