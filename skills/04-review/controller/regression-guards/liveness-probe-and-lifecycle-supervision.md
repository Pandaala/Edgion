---
name: liveness-probe-and-lifecycle-supervision
description: Use when reviewing controller lifecycle/liveness or startup-deadline findings; covers the fixed supervised event loop (single configurable startup deadline + JoinSet panic detection + leadership-epoch cancellation), give-up-triggers-shutdown, the /health deadman, the leader_job_alive gauge, the removal of hidden per-phase init deadlines (ctrl-center-02), plus five rejected hardening proposals.
status: fixed
finding_id: leader-wedge-recovery-and-worker-death
closed: 2026-07-17
knowledge_type: regression-guards
---

# Wedged Leader Never Restarts / Never Fails Over — FIXED (supervised loop + single startup deadline + deadman + gauge)

## Conclusion

The Kubernetes-mode event loops (`run_main_flow`, `run_serving_flow` in
`edgion-controller/src/conf_mgr/conf_center/kubernetes/center.rs`) now observe their
watcher tasks through a `JoinSet`-backed `select!`, arm a configurable pre-ready deadline
(`cache_ready_deadline_secs`, default 180 s; see the ctrl-center-02 section below) that is
disabled once caches are ready, and
cancel the caches-ready tail via a leadership-epoch `CancellationToken` so a demoted
replica cannot start leader jobs and report ready with them dead. Exhausting in-process
recovery (`MAX_CONSECUTIVE_FAILURES`) now calls `shutdown_handle.shutdown()` before
returning — in both leader-only and all-serve flows — so the process actually exits and
Kubernetes can restart/reschedule it. A `/health` deadman (`mark_lifecycle_terminated`,
observed via an inner `JoinHandle` so a lifecycle panic is caught too) backstops any
unforeseen terminal state. Each leader-job worker (ACME, conf_sync CA rotation, credential
manager) is wrapped by `spawn_observed`, publishing generation-gated
`edgion_controller_leader_job_alive{leader_job}`. The DNS resolver stopped being a
leader job on 2026-11-10; its runtime-owned task restarts itself after a panic.

The later [source-snapshot correction](source-scoped-watch-snapshots.md) extends
the resource epoch to required Namespace/resource tasks and workers, with
individual child supervision and descendant drain before runtime reset. Ordinary
relists no longer rebuild the epoch. Epoch cancellation must not be mistaken
for process shutdown when the leader-only cancellation arrives before its
LeadershipLost event. All-serve leadership transitions still preserve the
resource epoch. Conversely, real process shutdown takes precedence over a child
failure after all-serve teardown, and interrupts restart backoff; it must not
start another resource epoch. Historical verification below covers the original supervision
fix; the linked page records the broader correction's acceptance status.

Fix suggestions of the form "recheck `is_leader()` before starting leader jobs",
"`catch_unwind` in the callee", "auto-restart a dead leader-job worker",
"cancel the all-serve caches task from the leadership watcher", or "write gauge=0
unconditionally on every stop" are **not accepted**.

## Core Rationale

**Leader-only recovery across election terms (ctrl-recovery-03, fixed).**
Keep one failure budget per uninterrupted period of local leadership. Capture
the watcher cancellation state before cleanup cancels every watcher. After
descendants drain, honor process shutdown first, then return a demoted replica
to the election gate. A role-watch version change records even a demotion and
re-election between reads; successful renewals preserve the leader version.
Serialize the final budget decision with local role publication and interrupt
retry backoff on shutdown or role change. Only an exhausted current leader
requests process shutdown. The recovery-loop regression holds a descendant
through the eleventh failure and exercises demotion, immediate re-election,
and an uninterrupted term, plus process shutdown during first-failure drain.

**1. `JoinHandle` observation alone cannot detect a hang — it only detects a panic**

A hung task neither completes nor errors, so polling `JoinHandle`s catches self-inflicted
crashes but cannot wake a task waiting on an external operation. The design therefore pairs two independent
detectors — `JoinSet` completion/panic observation *and* a loop-level startup deadline —
and neither can be dropped: panics need the former, hangs need the latter. Normal watcher
completion (every watcher sends its event before returning) is proven safe to ignore via
the `biased` `select!` ordering, so the `JoinSet` arm never races a real event out from
under the loop.

**2. "A liveness probe that cannot fail is not a liveness probe"**

Before this fix, `/health` was an unconditional `200 OK` with no state at all — Kubernetes'
liveness probe existed on paper but could never observe the one failure mode it exists to
catch (event loop wedged, lease still held, Admin API still answering, readiness correctly
503 but nothing restarts on readiness failure). The recovery design keeps in-process
self-healing as primary (no pod restart for a recoverable fault) and treats `/health` as a
last-line deadman for states the in-process recovery didn't anticipate — but that backstop
has to be able to flip, or it is decorative.

**3. Give-up-without-shutdown was itself a wedge**

The pre-fix give-up path (exceeding `MAX_CONSECUTIVE_FAILURES`) returned
`MainFlowExit::Shutdown` from a detached lifecycle task with nothing downstream acting on
it: the process stayed alive, the Admin API kept answering, and `LeaderElection::run` kept
renewing the lease from an independent task — control plane dead, leadership held, probes
green. The fix makes both over-limit sites call `shutdown_handle.shutdown()` before
returning, which releases the lease (reusing the separately-fixed
`leader-election-wedge-and-lease P2` release-on-shutdown path) and lets Kubernetes restart
the pod so another replica can take over. All-serve mode previously had no give-up at all
(fixed 1 s/5 s sleep loop forever); it now shares the same failure-counter + backoff +
give-up logic via an `ServingFlowExit` failure-vs-benign split.

## Single configurable startup deadline (ctrl-center-02)

**Trigger.** Hard-coded inner deadlines fired before the operator knob
`cache_ready_deadline_secs` (then default 90 s): `PHASE_TIMEOUT = 15 s` bounded
Kubernetes Phase 1 (providers, including cluster-wide Secret and EndpointSlice
LIST + serial init) and Phase 2 (Gateway) in `kubernetes/controller.rs`, and
`CACHE_READY_TIMEOUT_SECS = 30` bounded the dependent-kind readiness poll in
`kubernetes/center.rs` (emitting `CachesTimeout`). FileSystem and etcd had the
same 15 s phase constants in `non_kube_common.rs` under a hard-coded 30 s
`wait_registry_ready`. A cluster whose initial load needed longer failed every
epoch deterministically; raising the documented knob changed nothing, and after
`MAX_CONSECUTIVE_FAILURES` every replica shut down identically.

**Correct behavior.** `cache_ready_deadline_secs` configures the readiness wait in
all three backends (shared default 180 s and `> 30` floor in
`edgion-controller/src/config/conf_center/readiness.rs`; FileSystem/etcd
validate it in their center constructors and pass it to `CenterBase`). Phase
waits use `ProcessorRegistry::wait_kinds_ready_unbounded`; Kubernetes
`wait_phase` has no deadline and still ends on child failure, epoch
cancellation, or shutdown. The caches task polls until ready and stops on
epoch cancellation; `LifecycleEvent::CachesTimeout` no longer exists. Do not
reintroduce an inner per-phase or poll deadline shorter than, or independent
of, this knob.

FileSystem and etcd apply this timeout while waiting for processor registration
and readiness. Revalidation enqueueing and ConfigSync publication can finish
later. See the [local deadline scope](../intentional-design/local-cache-readiness-deadline.md).

**Stable-run accounting.** `ran_stably` counts only time served after
`CachesReady`. Previously it measured from iteration start, so any
`cache_ready_deadline_secs >= STABLE_RUN_DURATION` (300 s) made every startup
expiry reset the failure budget and give-up could never fire. Both leader-only
and all-serve flows (`ServingFlowExit::Failure { ran_stably }`) use the helper.

**Accepted costs.** A genuinely broken source (for example RBAC forbids LIST)
now fails after the full deadline (default 180 s) per attempt instead of 15 s,
so give-up takes correspondingly longer. Local required-child exits now end
phase waits under ctrl3-02. If a live task leaves registration incomplete or a
processor unready, the local registry wait times out. Progress-based liveness (do not
count an expiry while a source is still making LIST/page progress) and per-kind
deadlines were not implemented; a single generous deadline was chosen instead.
The `--conf-dir` CLI override keeps the configured `cache_ready_deadline_secs`.

**Verification.** Unit tests: `phase_wait_has_no_inner_deadline`,
`caches_ready_poll_has_no_inner_deadline_and_stops_on_cancel`,
`only_time_served_after_ready_counts_as_a_stable_run`, Kubernetes/FileSystem/etcd
config default and floor tests. No live large-cluster run was performed.

## Local backend iteration teardown and administrative reload removal

ISSUE-005 identified an etcd Secret worker that captured old material, waited in
`read_status_json`, then resumed after the next iteration had initialized newer
material. `SecretHandler::parse` wrote the old value into the process-scoped
`ControllerRuntime.secret_store`; its dependency callbacks could requeue current
consumers through the same runtime's processor registry. Aborting the top-level
controller alone did not stop independently spawned workers.

The correction introduces an iteration-scoped `LocalTaskScope` using the existing
Tokio cancellation/TaskTracker pattern. Both local backends register kind tasks
before execution; their workers are tracked and cancellable across the entire
processing future, including initialization and status IO. `CenterBase` withdraws
CSS publication, cancels the iteration, aborts and joins its root spawner, then
closes and drains tracked descendants before clearing the old CSS and resetting
runtime stores. A stalled drain cannot time out into runtime reuse. Shutdown is
checked again before any successor starts. Startup failure, backend failure,
leadership loss and normal shutdown use this same boundary.

One serial worker per kind and inline status IO remain unchanged. This is a
local-backend resource-task ownership guarantee, not a redesign of leader jobs,
federation client shutdown, or status transaction leadership fencing.

For `ctrl-recovery-04`, cancelling an async FileSystem status writer could
leave its submitted disk write or removal running past the generation drain.
`FileSystemStatusHandler` uses the iteration's `TaskTracker::spawn_blocking`
for directory creation and writing in one job, and for sidecar removal, including
startup orphan cleanup. Each caller awaits its job. If the caller exits first,
the blocking closure still holds the generation open until the mutation returns.
Recheck this boundary when adding a sidecar mutation or changing handler construction.
`filesystem_rebuild_drains_submitted_status_write` and
`filesystem_rebuild_drains_submitted_status_delete` drive runtime events through
`FileSystemControllerBackend::launch`. Both hold the worker's submitted mutation
in the blocking pool across a sibling failure, check that the old registry
remains initialized during the drain, then verify the disk effect before the
successor processes its initial resource and persists its own status.

The user also approved removal of administrative full reload: Controller process
configuration is loaded at startup; changing scoped CLI tokens or Center settings
requires restarting every affected replica. Ordinary resource watches, Secret and
certificate updates, Kubernetes recovery, leadership transitions, and
`server_id`/`ServerReload` synchronization remain supported. Removing the endpoint
alone would not repair ISSUE-005 because etcd leadership transitions reuse the
same runtime. The separate Center consumer migration remains tracked as
`edgion-center-remove-controller-reload`, outside this repository with the
extracted EdgionCenter work; this tree has no copy of that task.

### Required local resource tasks and runtime recovery

The subsequent ctrl3-02 correction observes required local workers and kind
tasks during the generation. A completed task invalidates its generation even
when the watch is idle. After first readiness, failure of the generation or of
its replacement enters the shared Kubernetes recovery budget. Shutdown and
leader-only demotion retain priority. Before first readiness, local startup
still fails fast. The original teardown-only regression also asserted that an
unhealthy generation stayed parked until external shutdown; the recovery
contract supersedes that assertion and preserves its drain-before-reset checks.
See the [resource task recovery spec](../../../01-architecture/01-controller/03-config-center/03-resource-task-recovery-spec.md).

In Kubernetes, ctrl-recovery-02 exposed an earlier drain inside the required-task
supervisor. Withdrawing in outer cleanup alone allowed a failed generation to
serve or first publish during sibling cleanup, and credited drain time to its
failure budget. Both HA modes now serialize publication and retirement in one
`ResourceEpoch`. The required-child join retires it before cancelling siblings.
Queued readiness and all-serve promotion cannot start jobs for a retired epoch.
The leader-only demotion token remains independent of task failure. The
`required_exit_retires_publication_before_sibling_drain_in_both_modes` regression
holds sibling cleanup while checking readiness, ConfigSync RPC admission, late
publication, and the 299/300-second stability boundary. Recheck these cases if
task supervision, publication, or RPC admission changes.

For FileSystem and etcd, ctrl-recovery-01 exposed a process-boundary error:
returning success after requesting shutdown on the eleventh consecutive failure
left the standalone systemd unit stopped under `Restart=on-failure`. The local
lifecycle now returns the exhausted-budget error to the CLI. Its supervisor
observes the lifecycle task (including a panic), signals shutdown and retains
the terminal result through service drain. A clean SIGTERM still exits 0.
If services finish first, the CLI returns their result without waiting for a
stuck lifecycle. Recheck the binary exit status when changing this supervision
or the packaged restart policy. The Kubernetes-specific give-up sites above
retain their existing shutdown semantics.

The isolated CLI regression starts with an unsignaled handle and a service
waiting for shutdown. It requires the supervisor to wake the service, wait for
its drain to finish, and return the original lifecycle error within the test
deadline. The separate concurrent-shutdown test covers an already signaled host.

Earlier process verification used a separate Controller build with a single injected
FileSystem watcher error two seconds into each serving generation. The real
recovery loop retried ten times and exited 1 with the exhaustion reason. The
shutdown log used in that check is also emitted on drain timeout, so it did
not distinguish a completed network drain from timeout. The ordinary binary reached `/ready` and exited 0
after SIGTERM. The packaged unit was checked for `Restart=on-failure` and
exit-status overrides. This verification did not run a live systemd restart.

A task panic increments the Controller resource-task panic counter at its origin
and emits a structured error identifying backend, kind and task role. An ordinary
task error can trigger the same recovery without incrementing this counter.
Revisit this guard when changing task-spawn ownership, phase boundaries or the
readiness transition. An unresponsive task after readiness remains outside the
scope of completion-based supervision.

For ctrl3-02, the targeted lifecycle tests passed, including a real FileSystem
worker panic with ingress held open until the replacement became ready, an
idle etcd worker panic, failed replacement initialization and leadership
turnover during teardown. Common hook and Controller panic-event tests verified
payload redaction, exact counting and cancellation. The FileWatcher process
integration suite passed and its healthy metrics endpoint exported a zero
panic counter. Both shipped rule formats matched and the Prometheus alert rule
tests passed. The broader configuration-center run also exposed an independent
[Route status fixture failure](../../status/regression-guards/deterministic-condition-messages.md#route-reference-diagnostics).

### Earlier ARCH-092 evidence

ARCH-092 added cleanup when the local backend error channel closes unexpectedly.
Its tests established readiness withdrawal and reset behavior, but did not prove
descendant drain. That historical limitation is superseded only for the local
resource-task boundary described above; it never accepted stale Secret writes.
The current lifecycle tests retain unexpected closure, reported failure and
orderly shutdown coverage.

### Current verification

The targeted Controller suites passed: `conf_mgr::conf_center::` (301 passed,
6 ignored), `fed_sync::` (64), `authz::` (23), `api::` (166), and `config::` (92).
The CLI suite passed 101 tests. The local lifecycle regressions exercise revoked
and rotated CA material, cancellation during status IO, descendant drain before
reset, initialization failure, and shutdown during leadership turnover.
The local restart helper's real-subprocess regression passed, verifying retained
argv/environment/cwd, old-process exit before replacement, rejected stale owner
identity, and an untouched Gateway process. A second subprocess regression covers
cleanup during an in-flight restart: cleanup must stop the launch owner before
reading child PID files, so reaping the old child cannot launch a replacement
after cleanup. Both subprocess tests passed. Shell and Python syntax checks passed.

`cargo fmt --all`, workspace/all-targets check and clippy, agent-doc validation,
SSA force, metrics inventory, Pingora source policy, Gateway API transform
contract, and unit-test layout guards passed. Clippy retains unrelated existing
warnings. These results do not claim a live Kubernetes or etcd end-to-end run;
historical test results elsewhere on this page are not reruns.

## Fix Suggestions Not Accepted

- **Naive `is_leader()` recheck before starting leader jobs** — the flag is 2–10 s stale by
  design (the `within_deadline` lease-retention branch); skipping the start on a stale
  `false` while still unconditionally sending `CachesReady` produces the exact bug this
  fix closes (a replica reports ready with all leader jobs dead). The real fix is the
  leadership-epoch `CancellationToken`: the leadership watcher cancels it *first*, then
  sends `LeadershipLost`. The caches task checks cancellation before sending
  `CachesReady`. On receipt, `publish_epoch` checks the token again under the
  generation publication lock before opening registration and starting leader jobs.
- **`catch_unwind` in the callee** — the panic surface is inside the spawned watcher/leader-
  job tasks, unreachable from a caller-side `catch_unwind`; `JoinHandle`/`JoinSet`
  observation at the task boundary is the correct layer, and it also has to coexist with
  hang detection anyway (rationale 1).
- **Per-leader-job auto-restart on death** — rejected at the design-decision stage (P3
  depth = metric + alert only). A worker panic usually means corrupted state; a blind
  restart risks a panic loop. Recovery is by alert + operator action
  (Controller process restart).
- **Watcher-driven token cancel in all-serve mode** — `LeadershipLost` is routine and non-
  fatal there (the loop stops leader services and continues serving as a follower); a
  `CancellationToken` is not resettable, so wiring the all-serve leadership watcher to
  cancel it would permanently kill the caches task of any replica that briefly held
  leadership during its startup window — a designed-in follower outage. The wiring is
  deliberately different between `start_event_watchers` (leader-only, watcher-cancels) and
  `start_event_watchers_all_serve` (cleanup-only cancel) — do not copy-paste one onto the
  other.
- **Ungated gauge-0 writes on every stop** — ACME/rotation stop is drain-based (dropping
  the sender lets a mid-command worker run until it observes `recv() == None`), so on a
  fast stop→start cycle the OLD worker's observer can fire *after* the NEW generation
  already set the gauge to 1; an ungated 0-write there would wedge a live worker's gauge at
  0 and make the alert page permanently-false. Gauge→0 on orderly stop is gated on a handle
  actually being taken (`guard.take().is_some()`); gauge→0 on unexpected death is written
  only for a still-current generation, with the generation check and the write performed
  under the same lock to close the TOCTOU. `stop_leader_jobs` itself stays observability-
  neutral (it runs unconditionally on cleanup, including paths where nothing ever started)
  to avoid minting a forbidden 0-series for a job that was never spawned (e.g.
  `conf_sync_rotation` on a non-auto_ca leader).

## Credential observer atomicity

ARCH-094 corrects the CredentialManager callback to retain `SERVICE` across both
captured-generation comparison and its conditional Gauge-0 publication. The
private `confirm_dead_current` owner follows the existing observer contract (the
former DNS resolver leader job was the precedent). Stale or absent generations return false without metric
registration. A replacement cannot enter between a current-generation verdict
and that zero write.

Mirrored service tests use a thread-local Recorder on each participating thread,
pause the real Gauge setter, and verify the service lock is held before allowing
a replacement to publish Gauge=1. They also cover current, stale and absent
classification; existing supervision tests retain cancellation/panic/return
wiring coverage. This is not a claim of general start/stop atomicity, synchronous
abort, descendant drain or automatic restart.

## Re-evaluation Triggers

Re-open this decision only if:

- A post-ready progress-liveness feature is proposed. The startup deadline branch is
  disabled once `caches_ready` is set, so a hung controller task after readiness can
  still leave probes green. The [workqueue backlog warning](workqueue-producer-progress.md)
  requires sustained pressure and cannot detect every stalled worker.
- Leadership fencing is added. **Accepted limitation today: the `is_leader` flag's
  inherent 2–10 s staleness window** (a lease-design property) is unchanged by this fix —
  a demoted replica can run leader jobs for up to that long before the epoch token catches
  up. A fencing token/epoch check at the data-plane boundary would change the "naive
  `is_leader()` recheck" rejection above.
- Measured LIST or startup processing time invalidates current deadline sizing.
  The earlier 5000-key channel capacity was removed for `ctrl-proc-04`.
  `cache_ready_deadline_secs` is restart-bound (each
  recovery iteration re-arms with the boot-time value), so an undersized deadline
  becomes a *permanent* crash loop, not a one-time failure.
- A per-phase or progress-based startup deadline is proposed — it must not fire
  before, or independently of, the operator-visible `cache_ready_deadline_secs`
  (ctrl-center-02).

## Reference Cases

- Design doc: `docs/superpowers/specs/2026-07-16-leader-wedge-recovery-design.md`
- Implementation plan: `docs/superpowers/plans/2026-07-17-leader-wedge-recovery.md`
- Origin task (deleted on closure): `tasks/todo/leader-wedge-recovery-and-worker-death.md`
  (split from `tasks/todo/leader-election-wedge-and-lease.md`, whose P2 — lease release on
  shutdown — was fixed separately; see
  [leader-lease-release-on-shutdown.md](../../concurrency/regression-guards/leader-lease-release-on-shutdown.md))
- Sibling call-site cleanup that this fix builds on:
  [leader-jobs-call-site-consolidation.md](leader-jobs-call-site-consolidation.md)
- `edgion-controller/src/conf_mgr/conf_center/kubernetes/center.rs` — supervised
  `select!` loop, `run_caches_ready` epoch-token check, give-up-triggers-shutdown
  sites
- `edgion-controller/src/config/conf_center/kubernetes.rs` — `cache_ready_deadline_secs`
  validation and default
- `edgion-controller/src/api/mod.rs`, `edgion-controller/src/cli/mod.rs` — the `/health`
  deadman flag and its lifecycle-`JoinHandle` wrapper
- `edgion-controller/src/services/supervision.rs`,
  `edgion-controller/src/conf_mgr/sync_runtime/metrics.rs` — `spawn_observed` and the
  `edgion_controller_leader_job_alive` gauge
- `edgion-controller/src/services/{acme/service.rs, conf_sync_ca/rotation.rs}` —
  per-service orderly-vs-unexpected-death classification

## Resolution references

For `ctrl-recovery-05`, a live watcher task and an open etcd RPC can outlast a canceled
configuration subscription. In `EtcdWatcher::runtime_phase`, compaction requires a snapshot.
Any other cancellation drops the stream and resumes with backoff from the last processed
revision plus one. A cancellation header cannot advance that checkpoint. Only an accepted
create resets backoff because a rejected create can carry both flags. The Controller integration
test `edgion-controller/tests/etcd_watch_recovery.rs` exercises
these protocol responses with an open RPC, resumed event delivery and shutdown during backoff.

- `leader-wedge-recovery-and-worker-death` — 2026-07-17.
- `ctrl-center-02` (hard-coded init-phase timeout crash loop) — 2026-11-06.
