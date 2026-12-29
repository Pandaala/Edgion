---
knowledge_type: regression-guards
---

# Bounded public-origin response cache

ResponseCache is explicitly nominated by a cold-compiled HTTPRoute rule request plugin and
bound once after ordinary request plugins/body policy succeed. Authentication
and quota denial precede lookup. Runtime certificates include response companions
and preserve unsafe classification across conditions, reuse and policy masking.
The initial supported KeyAuth profile removes header credentials and publishes no
consumer fields. Authorization and Cookie always bypass.
Range, If-Range, If-Match, If-None-Match, If-Modified-Since and
If-Unmodified-Since also bypass before lookup or capture through one canonical
header-presence admission check; ordinary origin handling owns their semantics.
Real-tail repeated requests against a populated cache must show zero additional
LRU lookups, no pending capture lease, and successful ordinary origin dispatch.

Each admitted origin fill owns one private bounded capture arena. Its body callbacks copy
chunks without allocating or tracing. Reserve capacity without zero-filling
(finding cache-01). A single valid Content-Length sizes the arena exactly and
must match the body at EOS. Unknown lengths use the bounded full-size arena.
Already expired fills bypass compaction. Overflow, errors, cancellation and trailers discard the
private fill while origin forwarding continues. Store only the serialized
metadata capacity and charge any compacted body together with the old buffer
while copying. A reader can retain the resulting entry after its index removal.
Use the [process budget specification](../../../01-architecture/02-gateway/response-cache-capacity.md)
for process, visible, pending, transient and index bounds. Re-evaluate this
contract on changes to buffer growth or allocator ownership.

The real Gateway case `response_cache_process_capacity` warms 256 distinct
objects, then reads each one again. Both passes verify object identity.
The first pass must add 256 origin attempts, the second zero, and every replay
must carry Age. The storage tests separately cover compaction refusal, bounded
victim selection, reader pins and equal empty-store allocation at 128 MiB and 2 GiB.

Seal the actual final onion header at the canonical response_head_will_commit
boundary, before transport preparation. The seal requires the exact captured
Cache-Control, Date and Age contract. Terminal publication retains all integrity,
policy, origin, epoch and body checks; only a valid singleton Date may differ
after the locked H1/H2 transport rewrites it. A missing seal or recapture cannot
reuse an earlier seal. Plugin-side Date changes remain strict failures. Freshness
and replay Age stay bound to the origin timestamp, never the transport timestamp.
Publish only after actual typed clean terminal state and bounded finish_body.
H1 proves local flush; H2 proves accepted EOS, not peer receipt.

Truncation and trailer non-admission: the cache sits above Pingora's upstream session and is transport-agnostic, so
an H2 upstream that resets before END_STREAM reaches it as one of two shapes,
and both discard the fill (re-verified 2026-11-06 for the `edgion_v0.9.1`
rebase follow-up, origin `arch-05`):

- a terminal error: `lifecycle::finalize` abandons whenever `error` is set;
- a body that never saw EOS: `prepare_publication` (and `publish_pending`)
  refuse a pending fill whose `complete` flag was never set by `push(.., eos)`.

Any upstream trailer, valid or not, abandons the fill: the
`TerminalBeforeTrailers` body event and
`dispatch_upstream_response_trailers` with `Some(trailers)` both call
`abandon`, so trailer validity is never a cache-admission question. Whether an
H2 RST after a complete body counts as clean is decided by the fork's
end-stream watcher before Edgion sees the terminal event (see
[h2 end-stream wire observer](../../h2-grpc/regression-guards/h2-end-stream-wire-observer.md)).
Evidence: `storage_test.rs` `sealed_fill_without_eos_is_refused_at_publication`
pins the `complete` guard directly; `lifecycle_test.rs`
`terminal_error_discards_private_fill` and
`truncated_fill_without_eos_never_publishes` (sealed, partially written body
without content-length, so the downstream terminal succeeds and only the
completeness guard refuses it, with and without an H2 reset error); and
`response_cache_tests.rs`
`actual_typed_header_only_terminal_publishes_but_trailer_boundary_discards`.

The process-wide recency index is `edgion_algo::cache::DemandLru`. Admission precedes owned metadata/header/body
allocations. Decoded hit headers remain charged until context teardown because
Session may retain response_written. Bytes::from_owner keeps arena/control leases
alive through retained slices after eviction/replacement. Strict metadata decode
consumes every record; the seal/replay/publication contract checks gather first
case-insensitive field values into fixed borrowed slots in one complete metadata
pass. Finding all contract fields never permits skipping a malformed suffix.
Decoded origin headers use the same private supported-header/Date/Age parser as
capture. Decode checks integrity without reading the wall clock or constructing
a discarded Freshness value; stored monotonic origin freshness remains the sole
expiry/replay-age source. This preserves validation because the former decode
call used equal request/header instants: corrected-age addition had zero delay,
and wall-derived apparent age and TTL clamping could not reject the metadata.
Capture still samples its original clocks and applies the same age arithmetic.
Vary parsing remains independent at each boundary; this does not implement the
deferred boundary-local Vary reuse proposal.

Absent and empty values remain distinct; final transport still permits only its
separately validated singleton Date replacement. Corruption evicts only the matching current identity and
falls through before final headers. Postheader failures never fall back to origin.
Current response headers, trace/CORS/dye onion and veto execute once on replay.

Keys frame final method/path/query, validated Host/authority, effective normalized
headers, raw POST bytes SHA/length, selected successful GraphQL query proof,
runtime identities, publication epoch, Service/discovery and policy proofs.
Connection nominations reuse the canonical token iterator after bounded grammar
validation. A fixed borrowed index retains case-insensitive first-occurrence
membership within each synchronous lookup. Configured variations share one index
within their nonempty synchronous loop, freshly parsed after any request-body
scan; it never crosses an await, header mutation or callback boundary. Managed trace and integration-only
access_log are excluded; arbitrary x-* headers remain material. Vary can refer
only to represented fields. Header-name certificate hashes retain the same domain
prefix and ASCII-lowercased byte stream; bounded stack chunks batch digest updates
without changing normalization, admission limits or certificate identity.
These address and header identity rules apply to conservative GET and GraphQL.
The route-owned `sharePublicGet` profile for anonymous GET instead certifies only
explicitly declared variant dimensions. It separates the native request target,
physical and logical listener, rule, and origin, rejects credential-bearing
traffic at ingress and at bind, and refuses authentication and opaque DSL chains.
Its explicit public freshness also recognizes s-maxage. Conditional cache entries
on the same rule partition by the selected maxTtl, including milliseconds, so a
shorter policy cannot replay an object retained under a longer policy. See the
[public GET specification](../../../01-architecture/02-gateway/response-cache-public-get.md)
for the operator guarantee and regression boundaries. This implements the
request-sharing and capacity portions of gw-infra-05.

Contextual upstream-authority templates bypass before lookup; eligible literal
templates reuse canonical bounded rendering and actual consumed-result stamps.
Actual discovery/TLS/traffic/authority reports must match the expected contract
before fill and commit, without new selection or snapshot reload for reporting.

For gw-infra-05, Gateway full and delta updates previously retired the process
cache unconditionally. The publisher now preserves an active epoch on equivalent
Gateway traffic inputs despite changes to per-listener attached-route counts,
condition timestamps or the sync version. A repeated shared-listener conflict
can refresh condition timestamps while preserving the same admission decision.
The current Gateway and listener views still publish. Compare resolved TLS
material as well as the references. For a listener's serving Secret, only
`tls.crt` and `tls.key` supply the keypair. Rotating either must retire old
entries and fence in-flight fills. An extra `ca.crt` in that Secret does not
affect the keypair. Frontend client CA references are tracked separately.
Keep the fallback TLS identity
installed during a repeat full sync. Recheck the fingerprint when changing
the Gateway schema or introducing a new input to cache replay.
The request-filter gateway republication test exercises hits after both callbacks
and a miss after rotation. It changes bookkeeping on both the Gateway and the
certificate Secret and checks that a backend-only rotation can reuse the listener
index. The compressed watch regression sends delete and update for an identical
UID-less Gateway in one batch and checks that the former epoch is inactive.
A full list that supersedes a pending delete must also retire that epoch before
forgetting the watch history.
Keep this test at the watch decoder because a direct handler call bypasses
the coalescing boundary. The storage reload test covers pending fills and
same-name replacement. The [loopback Gateway reload regression](../../../../edgion-tests/integration/scripts/integration/test_response_cache_gateway_reload.py)
waits for a request to emit a test label from the new listener before checking
origin attempts. The operational annotation case failed with the earlier
Gateway binary and passed with the corrected one; the SNI change produced one
new origin response and the next request hit. Seeing a newer raw resource
version alone can precede runtime publication.

For gw-plugrt-01, HTTPRoute updates and equal EdgionPlugins replays used to
retire the process cache, making a warm, independent route revisit its origin.
HTTPRoute publication still commits the route tables and admission facts
together. Preserve an unrelated route's key across the update. The cache key
includes the matched rule, effective plugin runtime identities and origin
proofs. A fill started before a route's origin changed must remain invisible to
requests using the new origin, even if that fill finishes after publication.
An identical EdgionPlugins replay can skip composition. Watch and List stamp
their own sync version on decoded objects. A version-only change must publish
current source metadata while preserving the executable identity and the cache.
A decoded two-route List regression verifies that the unchanged route keeps its
rule identity and records the new sync version in both its route and match info.
The shared and dedicated scope projections must forward pending delete history
when a List supersedes a watch batch. The scoped relist regression verifies
that a recreated UID-less HTTPRoute gets a fresh rule ID while its sibling
keeps its ID, and that the next plain relist preserves both.
The plugin Watch/List regression verifies the published source version and
unchanged cache epoch, then changes the TTL and checks that the old epoch retires.
A fresh add delivered to the publisher starts a new plugin lifetime even when
the source compares equal. Follow the [key-scoped retention contract](../../plugin-runtime/intentional-design/edgionplugins-key-scoped-last-known-good.md)
when compression delivers an update.

The two-route loopback regression on a shared listener observed the independent
catalog origin count rise from one to two with the prior binary and remain at
one after the fix. After switching the products route to v2, it released an
outstanding v1 response, waited for terminal logging, then observed a fresh v2
response and a v2 hit for the same path. Re-evaluate this correction if rule compilation,
cache keys, origin proofs or publication inputs change. The
[publication lifetime contract](../../plugin-runtime/regression-guards/scoped-policy-runtime-publication.md#route-and-request-publication-lifetime)
describes the cost of composing route-family updates.

Publisher retirement atomically clears visibility and fences pending writers.
Install the replacement publication and release its writer lock before reclaiming
the old index. The index owns its destruction allowance through its final drop.
An old listener view only needs its small epoch charge after reclamation.
An admitted current epoch guard is standing infrastructure even when the index
is empty. Arc clones do not add charges. Successful replacement can leave a
distinct retired guard pinned by requests; refusal can retain the same inactive
guard in holder and old token with no extra charge until later replacement.
Residue therefore checks allocated minus infrastructure, pending, entries and
reader pins, rather than demanding total zero or assuming every alias is residue.
Numeric statistics expose neither keys/digests nor payload/header values.

For gw-infra-05 (response-cache-concurrent-misses), concurrent eligible lookups
could all dispatch to origin before terminal publication. Coordinate by the
complete bound key within a process. Make enrollment race-safe with publication,
charge coordination against the existing memory ceiling, and release followers
on abandonment, cancellation or retirement. Followers retain their own request
deadline and may replay only a visible, fresh entry through ordinary lookup.
Verify by holding the first origin response until multiple followers enroll,
counting origin attempts, and checking cleanup on both success and failure.
Any successful same-key insertion must detach the current registration under the
index lock and wake followers after unlocking. An independent origin request
can publish before the registered leader. Waiting for that leader alone can
exhaust a follower's request deadline despite an already visible response.
Refused insertion by an independent request leaves the active registration intact.
In an eight-client loopback run, the original binary made eight origin requests
with a 20 ms origin delay. The coordinated path made one with delays of 20, 80
and 160 ms, and eight with a 400 ms delay beyond the 250 ms wait limit.

Acceptance requires fresh actual request-denial and response-veto effects,
H1/H2 terminal/flush/cancellation, allocation/lease/corruption, generation and
same-read origin tests plus static/dynamic real-origin integration. Historical
C0 acceptance does not establish a completed public feature. Reevaluate on any
owner, callback order, metadata format, certificate, key, transport or ledger
change; fixture headers/body collection alone are not terminal trailer proof.

## Dynamic origin counts across replicas

RES-05 exposed a test assumption in `ResponseCacheDynamic` before its
[response field transitions](../../plugin-runtime/intentional-design/http-plugin-stage-selection.md).
The test server assigns an ordinal per process, fixture and port in
`edgion-tests/src/server/test_server.rs`. A miss on the third replica can
advance counts from `[1, 1, 0]` to `[1, 1, 1]` and return ordinal 1.
Comparing that response with the aggregate 3 rejects a valid miss.

In `edgion-tests/src/client/suites/edgion_plugins/response_cache/mod.rs`,
`dynamic_contract` fixes the sorted endpoint order for each phase.
`DynamicMissReceipt::observe` requires one logged upstream attempt and
exactly one counter increment matching the returned ordinal. A hit needs
zero attempts, Age, unchanged counters matching the last miss and identical
body bytes. Two bypasses can legitimately return the same ordinal on
different replicas. The aggregate still drives client address selection.

Exercise `dynamic_receipt_tracks_replica_local_ordinals_and_unchanged_hits`.
On a three-replica Kubernetes cluster with the corrected Vary configuration,
the unmodified client at `825d7b191` failed the initial ordinal assertion and
the corrected client passed the full dynamic scenario. Both static cache
tests passed as well. The earlier failure did not record per-replica counts.
Recheck the proof if backend membership changes during a phase, counters
become shared or the fixture allows concurrent requests with the same ID.

The later `updates/target` step needs a tracked fixture in both trees.
The local runner changes the EndpointSlice port. Kubernetes keeps Service
port 30001 and changes only its targetPort to 30002 so the cluster manages
EndpointSlices. Keep both exact directory exceptions to the Git `target/`
ignore rule. `response_cache_target_update_only_replaces_origin_port`
compares the typed resources against their initial versions.

Kubernetes enables shared response compression. With the original fixture,
the final response carried `Vary: accept-encoding` and successive probes
kept reaching origin. Disabling compression in a disposable cluster restored
hits. With compression restored, declaring `accept-encoding` in each cache
profile's `vary` list also restored hits and let ResponseCacheDynamic complete.
Keep this field represented even on the public GET profile. Check
`kubernetes_cache_profiles_cover_the_compression_vary_header` when changing
fixtures. Preserve the final transport Vary check in `prepare_publication`.

The same constraint applies to the Kubernetes DSL query-ID executor
(`kubernetes-integration-baseline-failures`). After the missing static routes
were added, both the full query and the rewritten ID request reached origin
with status 200. Declare the header on the static executor and the initial,
invalid, missing-provider and recovered dynamic fixtures so a policy change
cannot accidentally change the cache profile. Keep the zero-upstream hit
assertion and the aggregate origin count. Both the single and batch launchers
must supply all backend IPs even if Dsl or ResponseCache is the only suite
selected. A Service URL can observe a different replica on each call. The
focused Dsl run still failed its count after cache hits were restored until
the launcher supplied all three IPs. The batch selection regression failed
before the fix and passed afterward. Recheck with `query_lookup_` tests
and both live suites when changing shared compression or the cache key.
