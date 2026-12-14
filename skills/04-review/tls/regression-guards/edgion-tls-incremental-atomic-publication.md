---
name: edgion-tls-incremental-atomic-publication
description: Use when reviewing EdgionTls delta complexity, certificate/matcher coherence, last-known-good transitions, or collision logging.
knowledge_type: regression-guards
---

# EdgionTls publication updates individual host slots

## Conclusion and scope

The Gateway publishes resource entries, listener/hostname slots, exact attachment
candidates, and validity counts in one immutable TlsSnapshotData. The global
TlsStore and TlsCertMatcher share one ArcSwap; standalone stores are isolated.
Handshakes and the TLS section of /store-stats capture one snapshot for related reads.

Persistent rpds maps share unchanged entries, listener buckets, hostname slots,
and attachment buckets. Partial updates visit only changed resource keys and
their old/new hostname and attachment memberships, even when all resources share
one listener. They never clone the full resource table or rebuild a whole listener.

## Rationale and evidence

Canonical authority: skills/00-design-rules.md section S and
skills/01-architecture/02-gateway/11-conf-handler-guidelines.md section 3.1.

Before incremental-publication-03-edgion-tls, apply_partial_update cloned every
TlsEntry and rebuild_matcher_from_data traversed all certificates and hosts.
The matcher was published before the resource entries. The old handshake already
captured both matcher indexes consistently; there was no evidence that this
separate statistics/store window itself caused incorrect certificate selection.

The implementation is in tls/store/tls_store.rs and cert_matcher.rs. IndexDeltas
collects effective old/new memberships. TlsSnapshotData::apply_indexes copies
changed HAMT paths and reorders affected candidate slots. Shared canonical_key
and lookup helpers preserve Rfc6125HostnameMatcher normalization, exact-first lookup,
and single-label wildcard semantics. Other resource stores retain their representations.

## Preserved boundaries and limits

- TlsEntry.compiled.tls is the effective resource (TlsEntry.compiled also owns the
  cold-compiled handshake state published with it); validation records certificate validity;
  matchable additionally requires bounded attachment dimensions. Statistics count
  validation.is_valid, not matcher admission.
- Invalid updates can retain the old valid resource and set rejected_active.
  Previously valid hostnames and TLS policy remain usable only on still-authorized
  listeners. A repeated rejection with identical grants shares the entry. A valid
  update clears the flag and rearms rejection logging.
- Add denotes a new generation and cannot inherit a deleted certificate.
  Overlapping direct-call batches retain sequential add, update, remove semantics:
  update may retain an add from that batch; remove wins finally.
- Full replacement removes absent keys and retains a predecessor only for
  invalid same-key input with valid attachment dimensions. Full rebuild is intentional.
- All host collision candidates remain available. Ordering is oldest
  creationTimestamp, then namespace, then name; None timestamps retain None-first.
  Warnings compare member keys and winner identity, not Arc identity. Renewal and
  unrelated updates do not repeat unchanged collision warnings.
- Exact attachments retain persistent member keys even above 64. Overflow rejects
  the entire group; deletion back to 64 reconstructs bounded ordered candidates.
  Overflow warnings rearm on recovery.
- Work still scales with candidates in each affected hostname slot; persistent
  paths are not constant-time. Exact attachment runtime scans remain bounded by
  64 candidates and each resource's bounded hosts.
- Production writers rely on the conf-sync CacheData write lock. A second writer
  needs explicit serialization or CAS. No worker or cache implementation is added.
- This is not cross-kind atomicity with Gateway listener publications. Separate
  snapshot captures can straddle an update and must not be combined for one decision.

## Verification and re-evaluation

### Ordinary EdgionTls selection on shared listeners

For `res-02`, a namespace grant for one logical listener could previously
select an EdgionTls certificate for a different hostname on the same physical
key. Deterministic sorting of certificates did not constrain their eligibility.
`edgion_tls_hosts_intersect` now gates both parent status and grant projection.
One overlapping name suffices for attachment. The other names in a multi-host
certificate do not inherit permission from that overlap.

`GatewayTlsMatcherSnapshot::resolve_sni` resolves the winning listener
pattern in the same snapshot as namespace authorization, including eligible
listeners without their own Gateway certificate. Ordinary selection in
`tls_pingora` uses that predicate inside `match_eligible_sni`, so a stale
grant cannot authorize an SNI outside the listener's current scope. Exact names
precede the [longest matching wildcard suffix](wildcard-depth-gateway-api-vs-rfc6125.md)
(`res-02 follow-up B`), then listeners without a hostname. Equal patterns retain existing collision
ordering. The separate frontend-validation overlay still requires exact
attachment identity. Revisit if either path changes how it selects a listener.

In the original `res-02` verification, the Controller EdgionTls and route utility suites passed 48 tests, including
`edgion_tls_grants_and_status_follow_each_listener_hostname`. Gateway matching
passed 35 tests including `edgion_tls_sni_is_scoped_to_the_most_specific_live_listener`,
and 56 TLS callback and store tests passed. The six focused harness tests and
the local `TlsLastKnownGood` dynamic scenario passed. The latter changed only
the listener hostname and verified rejection and recovery with unchanged
certificate material. Shared-listener specificity was verified in unit tests.

### Frontend overlay hostname ownership

For `res-02 follow-up A`, a valid EdgionTls-only listener with no native
certificate or frontend validation can omit its frontend entry (`Omit`)
while still owning an exact name in `listener_names`. A wildcard frontend
decision could then select its own EdgionTls certificate for that exact name.
The defect affected server identity selection. Client authentication still ran.

The ClientHello callback checks a selected overlay's exact attachment with
`TlsSniSelection::owns_sni` before installing session policy.
`owner_policy` shares the ordinary selection rule and uses the same
Gateway snapshot as the frontend decision. An ownership conflict aborts the
handshake without trying a native certificate or ordinary EdgionTls. A missing
overlay retains the native path only within native certificate coverage.
For a deeper SNI, frontend policy still applies and a matching EdgionTls
overlay is required. Exact attachment authorization, namespace
checks, equal-pattern ordering and strict rejection remain independent gates.
Revisit when changing frontend eligibility, SNI precedence or fallback order.

Verification for this change passed 36 Gateway TLS matcher tests and 56
callback/store tests. The Unix `frontend_overlay_ownership` test drove ten
TLS 1.2 handshakes with pinned cross-namespace grants and distinct leaf serials
(11 exact, 22 wildcard), including listener addition/removal, a sibling name,
anonymous clients, ordinary selection, exact overlay and strict rejection.
The local `TlsLastKnownGood` scenario passed the wildcard-to-shadowed-to-restored
transition with a valid attachment and a hostname conflict in the SSL log.
It uses `AllowInsecureFallback` to isolate selection. The handshake test covers
mandatory client authentication. No live Kubernetes run was performed.

### Exact overlay selection after SAN compilation

For CAND-P1-1, a former per-resource index could be lost when SAN compilation
cloned the spec. The TLS matcher snapshot now owns the only exact attachment
index. Full, add and update publications use the final compiled entry for each
logical Gateway/listener and physical key. The handshake selects by that key
and SNI, checks the current listener namespace policy, then rejects conflicting
client-auth declarations. Explicit Namespace selectors reuse the selector digest
from the Controller's grant. Same and All are evaluated directly.

Revisit if another owner begins caching attachment membership separately or
if certificate selection or client-auth conflict handling changes.

### Incremental-publication verification history

Earlier focused verification: cargo test -p edgion-gateway --lib tls::store passed
22 tests; the broader tls:: selection passed 191 tests; the shared Rfc6125HostnameMatcher module
passed 19 tests. Coverage includes unchanged
same-listener hostname sharing, unaffected listener/entry identity, wildcard
deletion, exact priority, retained snapshots, attachment/listener migration,
rejection/recovery, overlapping batches, collision transitions, 64/65 overflow
recovery, unrelated candidate isolation, and full/partial equivalence.

TlsLastKnownGood exercises valid -> invalid -> recovered -> invalid Secret
hot reload and restores a valid Secret on success or failure. Controller rejection
may prevent an invalid Secret from reaching the Gateway, so this scenario alone
does not prove the internal rejection branch; store unit tests do.
Format, workspace check, workspace Clippy, agent-doc validation, SSA-force,
metrics-inventory, Pingora-source-policy, Gateway no-tracing, and git diff checks
passed. Clippy has workspace warnings, including the retained Arc<Vec<...>>
candidate representation; this is not a warning-free result. Independent review
returned LGTM, including a second review of the dynamic fixture-serial barrier.
Cross-process execution was pending in the earlier review because another
workspace occupied the integration ports. The later run is recorded above.

Re-evaluate on changes to event compression, writer ownership, hostname semantics,
attachment bounds, precedence, or snapshot consumers.

## Resolution references

- res-02 — confirmed incorrect EdgionTls hostname authorization on shared listeners.

- incremental-publication-03-edgion-tls — validated performance and publication
  consistency defect; implemented and independently reviewed, dynamic execution pending.
