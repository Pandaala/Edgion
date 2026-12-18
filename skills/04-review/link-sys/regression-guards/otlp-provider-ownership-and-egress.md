---
name: otlp-provider-ownership-and-egress
description: OTLP LinkSys identity, dial policy, shared generations and SDK teardown boundaries.
knowledge_type: regression-guards
finding_id: D0023
---

# OTLP provider ownership and safe transport

## Scope and invariant

OTLP/gRPC log export is owned by a dedicated LinkSys client. StringOutput retains
only a validated namespace/name reference; the key, never endpoint or resolved
address, is the diagnostic and metric identity. Preserve the original LogMeta
projection, first-healthy selection and TCP-level health interpretation.

The former inline sender duplicated providers/probes and passed raw endpoints to
SDK channels, TCP probes, metrics and logs. It bypassed canonical egress and made
URI secrets observable. A key-only sender cannot recreate a transport or probe.

## Mechanisms to verify together

- Resource origin grammar rejects unsupported/sensitive URI components before
  formatting errors. Process LinkSysRef deserialization bounds namespace/name;
  programmatic sender construction validates again.
- Controller AuthSpec/SecretSlot and shared TLS loading clear old material and
  dependencies, visit all refs even after failure, and publish complete material.
  Resolved secrets are schema-excluded and admin-redacted, but serialized for sync.
- Native Tonic 0.14 channel retains hostname authority/SNI while each connector and
  probe dial calls canonical EgressResolver on exact addresses. No hostname fallback,
  environment proxy or redirect path exists. Custom CA replaces System roots.
- An interceptor overwrites SDK environment metadata with the resolved bounded
  Secret-only map. Authorization metadata is marked sensitive. SDK internal logs
  are disabled and shared mandatory filtering suppresses tonic::transport/rustls/h2
  diagnostics even under RUST_LOG=trace.
- The shared per-key persistent runner publishes an immutable OTLP generation
  only after its bounded empty Export succeeds and desired fingerprint is still
  current. Invalid, unresolved, or unreachable same-type replacements keep old service.
  Candidate initialization and active health probing remain generation-local.
- Endpoint timeout covers headers only. The generation's Tokio worker bounds
  the entire SDK export future, including stalled responses and trailers.
- Retain cleanup before any await, close admission, drain for up to five seconds,
  then abort stalled work and join the task to release the exporter. Limit retirement
  to one generation; cancelled/concurrent shutdown waiters cannot orphan cleanup.
- Full/partial desired updates execute in the same ordered generic dispatch
  as Redis. A later unrelated delta cannot suppress an earlier OTLP key. Type
  changes, removals, and process shutdown use the persistent-runner lifecycle.
  OTLP store stats/counts report runner keys and participate in residue detection.

## Typed batch loss accounting

gw-infra2-03 exposed two gaps in the former SDK BatchLogProcessor path.
Void emit hid queue rejection and the SDK cleared failed batches without
updating Gateway counters. The logger factory now passes the source LogType
to OtlpLogSender for both primary and fallback outputs. OtlpLinkClient reserves
space before building a record. Refusal returns an error to AccessLogger,
which counts it once without retrying. No SDK queue follows admission.

PendingRecord owns exactly one typed drop until the entire export succeeds.
An error, timeout or task cancellation leaves the counter armed, including
unread records discarded on retirement. A timeout cannot establish remote
loss. Successful SDK responses are not per-item delivery receipts. There is
no durable replay, change to TCP health, or new log attribute or metric.
The queue holds maxQueueRecords plus a separate batch of up to
maxExportBatchSize records. scheduledDelay starts at first dequeue.

The transport test `typed_queue_and_export_losses_are_counted_once` exercises
mixed sources, a full queue, failed exports, timeout, successful drain and
cancellation of queued and in-flight records. All 13 tests in
`cargo test -p edgion-gateway --features test-util --test otlp_transport`
passed during gw-infra2-03 verification. The SDK 0.33.1 Tonic logs client
maps partial success to Ok even when the collector rejects records.
The live OTLP driver changes only the batch limit and checks collector batches.
Revisit on changes to admission, SDK result semantics, retirement or routing.

## SDK 0.33.1 upgrade boundary

OpenTelemetry API, SDK and OTLP exporter use 0.33.1 with defaults disabled and
logs-only features (plus grpc-tonic for OTLP). SDK internal diagnostics, metrics
and tracing export remain disabled. The historical SDK processor's pending-item
accounting no longer participates in Gateway batching.

OTLP 0.33 enables retries by default. PreparedTransport explicitly selects
RetryPolicy::disabled() for both the empty preflight and active SDK exporter,
retaining one attempt per export. Generation initialization retains its existing
retry ownership; this adds neither durable replay nor a new retry configuration.
The real transport target checks retryable Unavailable responses during both
preflight and active batch export, counting requests only after channel release.

The SDK's default Resource now uses unknown_service:<process.executable.name>
when service.name is not configured. Preserve SDK environment overrides and this
normal fallback. The former fixed queue, batch and delay values remain defaults.
Secret-only transport metadata remains unchanged.

## Source-order and reference-identity regressions

OTLP-REVIEW-001 exposed a gap outside the former OTLP owner: a resource changed from a
foreign provider to OTLP could keep its old typed client if an unrelated later
delta reached the global Webhook sequence fence first. All three production
source callbacks execute synchronous admission under the source-event lock
and finish unified registry preparation before publishing the source snapshot.
This orders full/partial publications, type-change cleanup, and subsequent
recreation without dropping unrelated deltas. Registry preparation has no
network await; provider connection workers retain their normal asynchronous
lifecycle. The historical predecessor-task chain was removed during
[HTTPDNS preparation](httpdns-prepared-runtime.md); its task-tail and failure
release mechanics are no longer current requirements.

OTLP-REVIEW-002 exposed a post-validation resolution gap: lenient admission kept
parsing an invalid `group`/`kind`, and the generic lookup selected a same-name core
Secret. Admission and OTLP resolution now share `validate_otlp_secret_ref`.
Invalid auth, CA, and mTLS references neither resolve nor register dependencies;
previous material and edges are cleared. Valid sibling references are still
visited, and TLS material is published only as a complete generation. The
`OtlpTlsSpec` adapter uses the shared TLS loader; other providers retain their
existing policy. Invalid references use the existing `InvalidKind` condition
reason with fixed field identities, without echoing malformed input. The Gateway
still independently validates before activation; the original defect was wrong
Secret resolution/transport, not a ReferenceGrant bypass or credential egress.

Historical regression tests forced successor polling before gated
generic full/partial OTLP dispatch, check all foreign typed maps and the callable
Webhook registry, and verified later same-key recreation and predecessor panic.
The async dispatch-tail tests were replaced when source publication became
synchronous. Current store tests verify runtime publication before source
publication, unrelated delta preservation, serialized source operations, and provider
ownership; see [prepared HTTPDNS runtime](httpdns-prepared-runtime.md).
The `simplify-linksys-runtime-ordering` maintenance refactor brings synchronous
OTLP shutdown under that same lock and removes the redundant dispatch sequence
and registry mutex. The source-order tests cover full/partial updates, rebuilds,
and admission; the isolated shutdown test gates the actual process-global lock.
The real transport lifecycle case also interleaves desired updates with shutdown,
checks zero current/retiring OTLP owners, and preserves an unrelated HTTPDNS key.
Runner generations and shared retained shutdown completion remain unchanged.
Controller handler tests cover invalid group/kind for auth, CA, and mTLS with
same-name Secrets and permissive grants, stale-material cleanup, valid sibling
dependencies, transport serialization, and recovery after correction. The isolated
OTLP driver adds live invalid-reference and registered-Redis-to-OTLP phases.
These cases do not claim to execute every older in-flight full-snapshot
interleaving or prove durable log delivery from unit tests.

Verification for these two corrections on 2026-09-12: runtime store 24, Controller
LinkSys handler 39, OTLP resource 7, and startup-drain 1 targeted tests passed.
The isolated dynamic run at
`tmp/integration_testing/otlp_testing_20260912_162325_83323/report.log` passed,
including both invalid-identity phases, registered Redis removal on OTLP restore,
all five identified shutdown records, and owned process/container cleanup.
The final Controller diagnostic wording adjustment followed that binary build;
workspace check and Clippy were rerun afterward. Formatting, agent-doc, SSA,
metrics inventory, Pingora source, English-only and gateway no-tracing guards
passed. Clippy still reports pre-existing workspace warnings. Independent final
code and knowledge review returned LGTM. Treat these as historical results when
later changes alter the call chain or task ownership.

## Evidence and verification limits

Independent design review required two rounds and resolved three concrete gaps:
pending-probe timeout ordering, unbounded SDK body reads/shutdown, and native
transport diagnostic leakage. The isolated transport spike compiled the native
channel/interceptor seam and exercised HTTP, HTTPS, custom CA, mTLS, hostname
rejection, environment auth suppression, stalled-body cancellation, current-thread
SDK workers and cancellation of a retirement waiter. That spike is design evidence,
not a substitute for tests of the repository implementation.

Repository verification included nine actual transport tests, the final isolated
dynamic run, focused unit/schema tests, repository checks and independent review
rounds on 2026-09-12. Treat these as
historical evidence when re-evaluating a later change. Resource/output, shared readiness and
Controller handler tests exercise schema/redaction/dependencies; the actual
production transport target is `edgion-gateway/tests/otlp_transport.rs`, and the
isolated Controller/Gateway/Collector runner proves live output and hot updates.
Do not interpret compile success or a TCP health gauge as delivery or teardown proof.

## Re-evaluation triggers

Revisit when changing SDK/tonic versions or feature unification, batching limits,
exporter shutdown, logging filters, resolver behavior, Secret/TLS policy, probe
deadlines, source dispatch ordering, or the number/ownership of log consumers.
The product still excludes OTLP/HTTP, tracing/metric export and durable replay.

Historical Round 1 lifecycle review found startup-error drain and rapid
remove/recreate retirement gaps. The armed startup guard remains. The later
user-approved [simple-removal contract](../intentional-design/provider-owned-runtime-and-simple-removal.md)
removes per-key deleting and deferred desired state: cancellation does not block
new registration, and brief retirement overlap is accepted. The OTLP cleanup
JoinSet remains solely for process-exit SDK retirement and its retiring count;
cleanup never mutates the runtime registry. Fresh verification is recorded in
the active task; the older no-overlap guarantee is superseded.

LinkSys auth.secretRef declares all four operator fields (name, namespace, group,
kind) in the structural CRD subtree so Kubernetes cannot prune unsupported group
or kind before typed validation. The focused CRD guard compares this subtree to
SecretObjectReference. Handler apply/delete clear both Secret and cross-namespace
reference managers; valid references to missing or denied Secrets still rebuild
their current wakeup edges. Malformed OTLP identities create no lookup edges.

Actual trace capture must use the production constructor (System DNS). The
integration-only StandardDns injection has Hickory DEBUG events containing queried
hostnames; those are not covered by the OTLP transport-target filter. This was
observed during the 2026-09-12 closure test and remains a separate custom-DNS
observability review item. Exposing operator-selected OTLP DNS requires revisiting
that boundary before claiming the same diagnostic contract.

## Actual-owner replay and captured HTTPS defaults

Common's `PreparedOtlpTls` retains actual LinkSys ownership, reference topology,
validated destination and one global TLS snapshot. It preserves full existing
OTLP identity/config validation before reuse, including explicit valid namespace
and name. Source proof runs even for HTTP and absent/disabled TLS; whole local
CA/client pairing runs only for active local TLS. Disabled local references stay
inert. HTTPS absent/disabled local TLS still consumes captured global defaults;
HTTP consumes none and continues rejecting enabled local TLS policy.

The private OtlpCandidate computes its fingerprint only after those proofs.
Consumed inherited axes enter the canonical secret/material digest, so an
unchanged resourceVersion cannot mask global TLS changes. The same candidate
supplies comparison and construction. Public construction starts from an actual
resource Arc; detached key/config/TLS/material entries are unavailable. Auth
parsing and sensitive metadata retain their existing contract; this migration
alone does not establish auth Secret reference authority.

PreparedTransport retains the owning TLS input alongside the single constructed
native Tonic 0.14 Endpoint and metadata. Initialization retries, exporter channels
and reconnects do not re-read global policy or clone TLS config/Secret objects.
Common owns canonical resolution and capability checks; Gateway keeps the sole
native conversion with explicit process System roots ([System CA single trust store](../../tls/regression-guards/system-ca-single-trust-store.md)), custom CA replacement,
mTLS, destination SNI, deadlines, H2 and canonical dial-time egress unchanged.
Pure preparation/hash checks do not parse PEM or emit TLS audit. Cold TLS
construction uses the audited canonical resolver. Live transport evidence must
come from the current `otlp_transport` target; historical results above do not
verify the reference migration by themselves.


## Actual auth material boundary (R9b)

The earlier Controller reference correction does not alone establish carried
Secret identity at every cold consumer. OTLP readiness, fingerprinting and
PreparedTransport now use Common checked_auth_secret, backed by the actual
PreparedLinkSysReferences auth slot and shared strict name/namespace comparison.
Valid payload bytes or unchanged resourceVersion cannot substitute for that field.
Matching material retains existing fingerprint encoding and header sensitivity.
Absent Secret stays unresolved; missing data remains fingerprint-unresolved but
transport-invalid; present identity mismatch is a fixed invalid-auth failure.
No submitted names or credential bytes enter the new error reason.

This does not change ownership or egress policy. Ordinary same-type NotReady
updates retain the current client; forced-generation retirement precedes NotReady,
and deletion/type changes still retire normally. Existing and new in-process
readiness/retention tests and the standalone OTLP transport suite are verification
controls, not proof of Gateway API conformance or all external provider services.
Raw default Secret aliases remain restricted to their existing finite consumers;
LinkSys non-TLS auth requires qualified material metadata.
