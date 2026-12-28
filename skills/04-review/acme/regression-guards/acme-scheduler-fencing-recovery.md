---
name: acme-scheduler-fencing-recovery
description: ACME scheduling uses one actor, Lease fencing, and a CRD status checkpoint.
knowledge_type: regression-guards
---

# ACME scheduler fencing and recovery

## Required invariant

`acme-scheduler-trigger-admission` is closed by three cooperating mechanisms,
not by using the EdgionAcme CR as a lock:

1. One process-local actor owns all per-key scheduling state. Each key has at
   most one active job, one coalesced pending trigger, and one earliest deadline.
2. Every attempt captures and repeatedly validates the current Kubernetes Lease
   fence: Lease UID, holder identity, leader term, and transition count. It also
   validates service generation, source UID/generation, deletion, processed
   generation, conditions, and the currently eligible listener selection.
3. `status.scheduler`, owned only by `edgion-acme-scheduler`, persists the source
   generation, attempt ID, consumed attempt count, attempt start, and next retry.
   The reservation must succeed before any CA operation begins.

The handler emits resource-change notifications for listener selection changes, authoritative
denial, and delete. A resource notification cancels pre-issuance work and leaves
one pending recheck. Once a certificate has been returned, it remains in memory
while publication revalidates source identity, ownership, and the same set of named Gateway listeners and physical keys. Reloading the
issued Secret preserves an otherwise unchanged selection.
Admin commands take pending priority and alone reset the
budget without requiring a new spec generation.

## Manual trigger documentation boundary

`acme-manual-trigger-documentation` corrected the Chinese operator guide's
unsupported `edgion.io/trigger` annotation example and the nonexistent
`edgion-cli acme trigger` recommendation in both languages. Document the
authenticated `POST /api/v1/services/acme/{namespace}/{name}/trigger` instead.
The route classifier requires `acme-trigger` on `Service`; a newly generated
CLI token must first have its hash and permissions configured on the Controller.

`api::trigger_acme` calls `trigger_resource`, which enqueues `AdminTrigger`.
A successful response establishes enqueueing only, not resource existence,
eligibility, or certificate issuance. A missing or closed service sender returns
HTTP 503; contact the leader with a running ACME service. In `check_resource`,
Admin resets the persisted attempt count and bypasses a same-generation future
retry deadline, but still passes the normal eligibility gate. The Ready check
also remains in force: a certificate outside its renewal window is not reissued.
An active job coalesces the command as pending work rather than starting a
concurrent attempt.

`EdgionAcmeHandler::parse` compares source UID/generation, ResolvedRefs
status/reason, and listener attachments; it does not consume an arbitrary
metadata annotation as a command. Ordinary notifications and startup preserve
the same-generation attempt budget. `persisted_attempts` resets it for Admin
or a new source generation. The existing
`persisted_retry_budget_resets_only_for_admin_or_new_generation` unit test
asserts these distinctions; this documentation correction does not change
runtime behavior or add tests. Its source and test review is current, while
the existing scheduler regression evidence below concerns the earlier fixes,
not a claim of a fresh live CA/API-server run.

The operator procedure is maintained in the
[English](../../../../docs/en/ops-guide/gateway/tls/acme.md#manual-trigger) and
[Chinese](../../../../docs/zh-CN/ops-guide/gateway/tls/acme.md) guides.
Re-evaluate these instructions if the CLI gains an ACME command, the handler
gains a supported trigger input, or Admin admission, retry-reset, renewal-window,
or authentication behavior changes.

Fresh closure verification for this documentation correction: all nine
`AGENTS.md` pre-commit checks passed, including workspace check/clippy and
global agent-doc validation. No live CA/API-server test or full workspace
test run was performed for this documentation-only correction.

## Side-effect boundary

The attempt guard runs before account registration/persistence, order creation,
each challenge activation, finalization, challenge/lifecycle status writes, and
Secret/EdgionTls publication. Long CA polling and propagation waits select on
the same cancellation token. Existing certificate Secrets require UID and resourceVersion.
EdgionTls reuses them when present. Both forced SSA updates check the API
name and namespace against the destination derived from the actual attempt. All active generated output
identities are validated before the first output IO. These identity checks do not
replace the fences or the separate [certificate ownership check](certificate-secret-ownership.md). The Lease and source resource are re-read around
the authority decision; transient reads fail closed and wait inside the guard,
without discarding an order or registered credentials. Existing account Secrets
use the original UID/resourceVersion for merge-patch; after a conflict, valid
concurrent credentials win and an empty same-UID target can be retried. Replaced
or malformed account Secrets are never overwritten.

This is not exactly-once ACME and not a multi-object Kubernetes transaction. A
CA request accepted immediately before cancellation cannot be recalled. An
absent target can also be created concurrently after its read. Later authority
checks prevent further stale progress. Once a certificate has been returned,
transient publication and checkpoint failures retry without another order.
Certificate ownership conflicts stop publication and retry only the Failed
status write. The persisted conflict reason blocks automatic retries for
that generation. Resolve the conflict and use Admin or change the spec.

## Recovery and classification

Startup lists all watched namespaces and retries transient list failures. It
feeds `StartupCheck`, which preserves the persisted retry budget and future
`nextRetryAt`. A confirmed source 404 deletes the actor state; other GET errors
retain it and schedule a control-plane recheck. A new spec generation ignores
the prior checkpoint. Successful publication clears the checkpoint. Failed
issuance persists lifecycle failure and the next retry checkpoint before the
actor becomes idle; persistence failure is retried without contacting the CA.
Without evidence of an issued certificate for the target, recovery marks an
interrupted fifth attempt as `Failed`. A failed terminal write schedules another
control-plane check without reserving a sixth attempt.

### Scheduling a Ready certificate

`ctrl-svc-04` corrected repeated orders for certificates shorter than the old
720-hour default. In `service.rs`, `parse_cert_info` reads the leaf validity.
Lifecycle SSA persists both `certificateNotBefore` and `certificateNotAfter`
across failures. Publication and Ready recovery use the same `renewal_time`.
The lead is one third of the actual lifetime, raised by an optional
`spec.renewal.renewBefore` minimum only if it fits strictly inside both the
lifetime and the time remaining at publication. A delayed publication already
inside the default window uses one third of the remaining span at publication
before applying any usable minimum. To prevent near-lifetime minima from
producing minute-by-minute orders, reserve the smaller of 24 hours and one
third of the usable lifetime before the first renewal. This preserves a
14-day lead on a 21-day certificate.
Never recompute that span from the current clock on every check.

Missing or invalid start times fall back to a valid `lastRenewalTime`.
Without either start, Ready recovery initiates renewal. Both scheduling paths
limit positive check intervals to the time until a future deadline. A zero
interval falls back to five minutes. Reject malformed or expired leaves
before writing the Secret and route them through the issuance failure budget.
If scheduler checkpoint cleanup outlasts a valid leaf's renewal deadline,
recheck immediately. Ready checks that are due also proceed immediately.
Revisit when changing the
[scope of CA-directed renewal](../intentional-design/renewal-scheduling-scope.md)
or changing lifecycle status ownership or the CRD defaults.

The original `ctrl-svc-04` verification passed 74 Controller and 20 resources
ACME tests plus CRD coverage. After the scheduling follow-up, the same ACME
selections passed 77 Controller and 21 resources tests. A generated leaf
and in-memory Kubernetes transport exercise publication and startup recovery.
The elapsed checkpoint delay is simulated at the scheduling function.
The scheduling cases exercise a 6-hour deadline, a 21-day certificate with
a 14-day minimum, delayed publication, oversized minima and recovery with
missing timestamps. These are local checks without a live CA or API server.

### Renewal after repeated failures

`ctrl-svc-02` corrected a shared five-attempt cutoff. The fifth failure used
to leave no retry deadline, and startup restored an exhausted count. A failed
renewal and a failed first issuance both report `Failed`, so phase alone cannot
choose a retry policy. Lifecycle SSA must retain the last published expiry
and Secret name across attempts, without claiming conditions, challenges or
the scheduler field. An omitted field can lose its value under SSA.

`check_resource` uses a parseable `certificateNotAfter` and a `secretName`
matching the configured destination as renewal evidence. The name alone
does not authorize Secret writes. Missing evidence (including older status
that already lost these fields) or a renamed destination keeps the finite
budget. An exhausted resource without evidence needs operator intervention.

`AttemptPlan::retry_delay` bounds renewal backoff to 5 minutes through
24 hours. Before expiry it first limits the delay to half the remaining
lifetime. Expiry does not stop retries. A future `nextRetryAt` gates ordinary
checks even after five attempts. Revisit if publication identity, the
ownership conflict reason or lifecycle field ownership changes.

`LeaderFenceValidation` distinguishes `Current`, authoritative `Lost`, and
`Uncertain(kube::Error)`. It checks local leadership both before and after the
Lease GET so a local step-down during the read cannot validate an old attempt.

## Scheduler clearing and the structural CRD

Clear the checkpoint by omitting `status.scheduler` from this manager's SSA
payload, keeping `status: {}`. The CRD declares a non-nullable object: explicitly
sending `scheduler: null` is rejected with HTTP 422, leaving a published
certificate stuck in the checkpoint-clear retry loop. Do not weaken the CRD or
use a broad status replacement to work around this contract. Preserve the source
UID/resourceVersion fence and the independent lifecycle/condition/challenge
writers. This relies on the documented single scheduler field-manager owner;
re-evaluate deletion semantics if another manager owns the same field.

The Ready-recovery regression must assert absence, not JSON indexing plus
`is_null()`, which also returns true for a missing field. Real API-server dry runs
in the Center alignment topology reproduced the null rejection and confirmed
that omission removes the scheduler while preserving Ready and certificate
expiry. Full runtime recovery/renewal evidence is tracked separately in the
sibling Center alignment task; a mock Kubernetes response alone cannot establish
SSA deletion behavior.

## Regression anchors

- `edgion-controller/src/services/acme/service.rs`
- `edgion-controller/src/services/acme/acme_client.rs`
- `edgion-controller/src/conf_mgr/conf_center/kubernetes/leader_election.rs`
- `edgion-resources/src/resources/edgion_acme.rs`
- `config/crd/edgion-crd/edgion_acme_crd.yaml`

The in-memory Kubernetes transport tests cover Gateway republication during a Secret write,
operation-guard transient reads and cancellation, exhausted interrupted-attempt
terminal-write retries, and existing-account Secret conflicts (concurrent valid
credentials, still-empty target, replacement UID, and corrupt credentials).
The renewal regression `renewal_survives_fifth_failure_and_respects_checkpoint_on_restart`
simulates a failed account Secret read and replaces the lifecycle manager's
fields on apply. It checks the retry deadline, startup and ordinary notification
admission, ownership conflict, destination change and recovery past expiry.
For `ctrl-svc-02`, `cargo test -p edgion-controller --lib acme -- --test-threads=2`
passed all 62 selected tests. These tests do not run a real CA or Kubernetes API server.

Re-evaluate this design if ACME work becomes multi-leader, certificate material
must survive a process crash before publication, or another controller begins
writing `status.scheduler`.
