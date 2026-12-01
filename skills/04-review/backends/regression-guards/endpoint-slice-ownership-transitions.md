---
name: endpoint-slice-ownership-transitions
description: Use when reviewing same-key EndpointSlice relabels, compressed delete-to-recreate batches, affected-Service rebuilding, or retired backend runtime state.
knowledge_type: regression-guards
---

# EndpointSlice ownership transitions rebuild both Service generations

## Conclusion and scope

`ServiceDiscoveryCoordinator::update_endpoint_slices` treats every incoming EndpointSlice as an
upsert against the single `CoordinatorState::endpoint_slices` source store. If the same resource key
moves from one `kubernetes.io/service-name` owner to another, both the owner from the stored record
and the owner from the incoming record are affected. The transaction rebuilds both Service
projections from the resulting source state and publishes one joint generation.

This rule covers ordinary updates and conf-sync batches where remove overlaps add or update for the
same key. A replacement is visible only through its new Service. Retired endpoint runtime state is
detached and removed or drained; a late completion carrying the old membership and endpoint
identity is rejected.

## Rationale and evidence

The former `EpSliceStore` forward/reverse indexes could diverge when an `add` overwrote an existing
key. Production mutation now belongs only to `ServiceDiscoveryCoordinator`; `EpSliceStore` is a
read-only compatibility facade over the published generation.

In `update_endpoint_slices`, add and update inputs are normalized into one incoming map. Before an
incoming record replaces the stored record, the coordinator inserts the stored record's Service key
into the affected set, then inserts the incoming Service key. A remove that overlaps incoming data
does not delete the replacement, but marks it fresh so a compressed delete-to-recreate receives a
new source identity. For gw-infra-03 the coordinator stages the source records and
their Service-to-Slice key index together. Both projection passes filter the affected
owner's bucket, sort by the same source keys, and retain the existing DNS admission
rules. A conf-sync relist includes retained Gateway-local records in the resulting
index. Each changed Service prepares its own runtime cell before joint publication.

Retirement freezes old endpoint eligibility under the completion lock and revokes the outlier
identity before the joint swap. Readers holding the old projection can still select from its
frozen entries. If the old Service source no longer exists and owns no remaining slices, the
new generation omits its projection.

For gw-infra-02 (`service-discovery-activation-and-draining`), publication used to expose
new selectors before a shared runtime cell had their entries. A continuously ready endpoint
could therefore yield HTTP 503 during an update. Each rebuilt projection now owns fully
initialized entries and its own affinity cache. A semantic no-op reuses the projection.
The drain inventory counts retired wrappers with scored attempts, including same-address
owners retained across rebuilds. See the
[publication specification](../../../01-architecture/02-gateway/service-discovery-publication.md).

During retirement the passive store keeps each Service's ejection records until all
its old endpoints have been fenced. An admitted failure on a still-attached sibling
therefore observes the ejection cap of the same membership. Freezing reconciles the
passive cooldown under the endpoint completion lock.

## Alternatives and limits

Do not restore a separately mutable Service-to-EndpointSlice reverse index or derive cleanup from
raw add/update/remove counts. The resulting source state and the union of old and new owners are the
ownership contract.

A key-only delete uses the stored Slice to remove the previous membership. The
last member removes its bucket. Deleting the Service first leaves its independent
Slice sources discoverable until their withdrawals arrive. A snapshot captured
before withdrawal may still own the old Slice or backend; its lifetime cannot
restore the removed source key. The index owns keys only.

The Controller sends runtime creations as Watch updates. When a Service or
EndpointSlice key is present at dispatch and the same compressed batch contains
a deletion, the Gateway sends the final value as an add. This retires the old
source even for identical UID-less replacements. A plain update retains the
usual identity rules. A full List supersedes queued Watch history, so an
identical UID-less snapshot alone cannot prove recreation.

A Service resource that still exists without EndpointSlices may retain an empty Service runtime
cell. That is a valid empty projection, not stale endpoint ownership; it contains no active endpoint
entries. This guard does not define Kubernetes event classification or cross-kind ordering outside
the discovery coordinator.

## Verification and re-evaluation

For gw-infra-02, 614 targeted Gateway tests passed across backends, load balancing,
discovery Watch dispatch and HTTP session persistence. The joint-membership test
holds a completion lock during a two-Service update and selects through both Services
before and after publication. The ejection-cap regression exercises the same interleaving
with both an active and an expired cooldown. The drain regression commits a retained
scored attempt after a cleaner sweep and observes registration and independent removal.
The HTTPRoute Basic integration run passed with `ServiceSliceSourceIndex` sending
traffic during sibling endpoint addition and withdrawal, then observing HTTP 503
after the last ready endpoint was withdrawn. Its final cache-residue check passed.

The Gateway Watch test `compressed_watch_recreation_retires_uidless_discovery_sources`
dispatches both kinds through their production handlers. It covers ordinary
updates, identical delete/update replacements, late health completions and final
withdrawal.

The coordinator unit tests cover:

- a same-key ordinary update from Service `old` to Service `new`, including removal from the old raw
  projection, retirement of the old runtime entry, rejection of a late health completion, and sole
  publication under the new Service;
- a remove-plus-add compressed recreate for the same key after the old Service source disappears,
  including removal of its unavailable projection and runtime cell.

Verified on 2026-09-20 with:

```text
cargo test -p edgion-gateway --lib backends::discovery::coordinator::tests::endpoint_slice_
```

Both targeted tests passed at that time. Re-evaluate this guard if EndpointSlice mutation leaves
`ServiceDiscoveryCoordinator`, the source/index transaction boundary changes, affected-Service
calculation changes, or runtime activation is separated from joint generation publication.

On 2026-11-30 all 57 coordinator tests passed, including a full-scan membership
oracle and a real cleaner subprocess with a retained old selection. Each projection
pass visited exactly two candidate keys with two owned slices and 10,000 unrelated
slices. The [coordinator tests](../../../../edgion-gateway/tests/unit/backends/discovery/coordinator_test.rs)
retain the candidate-count workload.

## Resolution references

- `gw-infra-03` closed after both projection passes began using the Service's
  indexed slices. The remaining costs of staging maps, reserving epochs,
  normalizing each affected Service twice and computing inventory statistics
  are accepted. Revisit if measurements show that discovery updates queue up
  and delay endpoint withdrawal.

- `endpoint-slice-ownership-transitions` — fixed and regression-covered on 2026-09-20; source:
  `edgion-gateway/src/backends/discovery/coordinator.rs`.
