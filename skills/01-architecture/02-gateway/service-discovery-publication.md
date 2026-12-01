# Service discovery publication and retirement

An HTTP request can select a ready, eligible endpoint throughout a rebuild of
its Service. For example, adding B while A remains ready and eligible lets a
selection use A before publication and the ready set {A, B} afterwards. The
membership choice linearizes when selection loads the joint discovery generation.
Health and policy updates within a membership retain their own timing. An attempt
that has already captured its generation may finish using it.

## Ownership and ordering

Each available Service projection owns its port sections, selectors, backend
wrappers and a runtime cell constructed for exactly those wrappers. The cell
can publish policy revisions for the same membership. A semantic no-op shares
the original projection. A changed projection gets a separate cell and an
empty session-affinity cache. Sticky builders can only populate their own
projection. Ordinary health and outlier selection continues to apply even on
a retained snapshot. The existing fresh-health and shared transport-counter
rules apply to rebuilt endpoints.

1. Under the coordinator writer lock, stage source updates, reserve epochs
   and prepare all affected projections with their initial runtime entries.
   Missing sources, invalid epochs, unresolved sections and empty ready sets
   retain their individual error semantics.
2. Freeze each superseded endpoint under its completion lock before publishing
   the new membership. A completion admitted under that lock finishes before
   freezing. A waiter that finds a detached endpoint discards its result.
   Health and outlier writes also require the exact endpoint and policy
   identities. Frozen eligibility remains readable by old selections. Keep a
   Service's passive ejection records through the freeze of its last endpoint.
   A failure completion still admitted on a sibling must count the ejections
   already visible in that membership against its configured percentage cap.
3. Publish the complete Service map with one store to the coordinator's
   existing generation pointer. This store covers every changed Service in
   the transaction, including withdrawals. A request performs no waiting,
   retry or fallback to another membership to capture its projection.

The current generation is the lookup authority for Service policy writers,
request selection and debug inventory. Health and outlier policies can exist
before the Service. Policy-only updates retain the membership, wrapper
identities, affinity cache and existing degrade-counter ownership.

## Drain accounting

The integration-mode debug field `draining_backends` counts registered retired backend wrapper
generations awaiting cleanup. Each generation owns its scored upstream
attempt count. LeastConn and EWMA account at successful upstream connect.
Shared transport counters and the number of withdrawn IP addresses cannot
identify which generation owns an attempt. A retained selection can connect
after retirement. Its drain registration and cleaner removal must be ordered
so a live retired owner remains discoverable. Each retired generation drains
independently, even when its socket is still ready in the new generation.
Zero-count registrations may remain until the next cleaner sweep.

## Acceptance

- During a real two-Service EndpointSlice update, readers can select from the
  old complete generation while publication is pending and the new complete
  generation after the swap. Exercise ordinary round robin without a health
  policy, retained selections, and withdrawal of the last ready endpoint.
- Overlap a health completion with retirement. An admitted write is frozen;
  a late health or outlier result cannot change the replacement or the frozen
  old endpoint. Cover a replacement that reuses the same address.
- A late affinity builder can never overwrite the current projection's map.
  Policy-only updates and no-op discovery refreshes preserve membership.
- Hold scored connections through repeated same-socket rebuilds, include a
  late connect on an old selection, then close each owner and run the cleaner.
  The debug inventory tracks each registered generation exactly once.
