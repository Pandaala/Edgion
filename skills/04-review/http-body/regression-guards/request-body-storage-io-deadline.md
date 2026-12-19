---
name: request-body-storage-io-deadline
description: Review request-body spill, replay, materialization, snapshot reads, scan scheduling and storage timeout cleanup.
knowledge_type: regression-guards
---

# Request-body storage deadlines and blocking task cancellation

## Conclusion

For `shared-scan-capacity`, the decision to remove both fixed job limits
superseded tuning the scan count. `request_body/storage.rs` submits blocking
scans and file operations directly to Tokio. The former process-wide gates
made unrelated requests wait before submission even when workers were free.
This change makes no throughput or latency claim. Under load, queued work can
retain inputs, and slow disk calls can delay other users of the blocking pool.
[Retained storage budgets](request-body-aggregate-budget.md) still apply.

`run_storage_io` starts the nonzero `storage.operationTimeout` deadline before
submission. It covers queue time and execution of one spill, replay,
materialization or snapshot operation. Expiry reports `execution_timeout`.
The worker checks the deadline before starting work and when work returns.
Tokio can poll a completed join before an expired timer when both are ready.
The worker rejects late results even in this case. A result already available
before the deadline can succeed when the waiter resumes late.
The `edgion_request_body_storage_io_inflight` gauge follows the pending or
running operation. Completed output can outlive the gauge entry.

## Explicit scans

For `shared-scan-capacity follow-up 03` (`request-body-scan-deadline`),
the former scan exclusion allowed a stalled synchronous read to hold a
caller indefinitely without a request deadline. Disk and mixed snapshots
now use the owner's `storage.operationTimeout` separately for blocking-pool
queueing and each `SnapshotChunks` read of up to 64 KiB. A short read does
not renew the chunk deadline. Memory-only scans and parsing have no storage
timer. Total latency can exceed one timeout even on a healthy scan.

`run_cancellable_scan` supervises one blocking job with one resettable timer.
`ScanClock` publishes the current deadline or zero during processing. The
waiter samples time before loading the deadline so the next check cannot
skip a newly started read. The worker checks expiry at dispatch and on read
completion even when the waiter runs late. The scan stays outside the
standalone file-job gauge. Timing out releases the caller while a running
read retains its snapshot and scratch reservations until it exits.

Storage expiry returns `StorageFailure`. DSL maps this to `BodyAccess`
(HTTP 500) without settling the reserved scan budget. GraphQL POST cache
binding skips the cache on digest failure. WAF cached prefix reads use
`read_range` and HMAC digest checks use `sha256`. Storage failure follows
their existing policy (500 for WAF and HMAC conditions, opaque 401 for
standalone HMAC). Uncached WAF prefix capture is a separate operation.
`scan_before_deadline` uses the earlier route or gRPC deadline for these
non-DSL callers. Expiry skips cache binding or stops HMAC and WAF with 504
and the request error source, never a downstream capture 408. DSL retains
its enclosing VM deadline and error policy. Revisit if a new
scan consumer needs a separate request deadline or chunk boundaries change.

## Cancellation and ownership

Aborting a Tokio task can leave its closure in the queue until a worker
dequeues it. In `run_blocking_work`, only the waiter owns pending work
strongly. A worker claims it by upgrading a weak reference and takes the
closure under a per-job lock released before executing it. Dropping the
waiter before that claim releases the inputs, their reservations and the
storage gauge even while the pool is saturated. Queue metadata and the weak
allocation can remain until dequeue. After the claim, a running syscall
can finish after timeout and retains the resources it uses. A running Body
scan checks cancellation between chunks. A running string parse can finish
after cancellation. See [DSL scan ownership](../../dsl/regression-guards/json-body-scan-single-blocking-job.md).

Capture is transactional around blocking I/O: `BodyStorage` is changed to
`Poisoned` before spill creation or append, and the disk state plus captured
length are committed only after timely success. Spill creation uses an
anonymous/unlinked temporary file immediately; the blocking closure owns only
the file handle needed to finish safely, so an active syscall that outlives its
waiter cannot leave a named request-body file behind.

Replay uses positional reads and advances its cursor only through Pingora's
synchronous `consume` callback after a complete chunk is returned. Deadline,
short-read, join, or I/O failure returns an internal storage error, publishes no
chunk, and permanently fails replay for that request.

## Protocol Semantics

- Storage expiry is `BodyReadError::StorageFailure`, not client `Timeout`.
- Capture failure disables HTTP/1 reuse because unread downstream bytes may
  remain. Pingora's same keepalive operation is a no-op for HTTP/2; dropping the
  unfinished request resets only that stream, leaving sibling streams usable.
- A replay failure happens after complete capture and does not manufacture an
  incomplete EOF for the upstream.

## Re-evaluation Triggers

- The temporary storage backend gains an interruptible async file API.
- Mixed scans and file operations cause blocking pool contention or sustained
  retention of queued inputs.
- Explicit scan jobs receive their own wall-clock contract covering both
  scanner CPU and disk reads.

## Reference cases

For the explicit scan deadline change, 995 Gateway library tests passed
across request bodies, DSL, response cache, HMAC, WAF, request access
policy, request restriction and runtime conditions. All six new cases
passed five additional runs. They cover queue expiry and input release,
stalled push and mixed pull scans, cancellation and retained storage
budgets, slow parsing between reads, late worker completion, and expired
HMAC and cached WAF requests. The stalled read is simulated with the
storage test hook. These tests do not measure production disk latency.

During the initial removal of both gates for `shared-scan-capacity`, all 705 Gateway library tests selected by
`request_body:: plugins::http::dsl plugins::http::request_mirror storage_io` passed.
`blocking_jobs_can_start_beyond_the_former_limit` started 33 jobs before
releasing any of them, separately for scans and file operations.
`queued_storage_timeout_and_cancelled_scan_skip_work` covers cancellation
before execution. `cancelled_running_scan_keeps_input_until_completion`
checks ownership after a scan starts. These checks do not measure capacity.

Follow-up coverage includes `queued_spill_releases_reservations_before_the_worker_is_available`
for queued cancellation, timeout metrics and budget reuse,
`expired_queued_storage_skips_io_even_before_waiter_resumes` for delayed dispatch,
and `storage_deadline_checks_completion_when_waiter_resumes_late` for both sides
of the completion deadline.

After the ownership and deadline fixes, the same Gateway library filters
passed 709 tests. Six focused cases covering queued and running cancellation,
deadline ordering, spill reservations and isolated disk slices also passed
ten consecutive runs. These are functional tests, not load measurements.

- `edgion-gateway/src/request_body/storage.rs`
- `edgion-gateway/tests/unit/request_body/storage_test/storage_io_tests.rs`
- `edgion-gateway/tests/unit/plugins/runtime/session_adapter_test/storage_io_tests.rs`
- `skills/04-review/http-body/mandatory-design/request-body-policy-egc-hot-reload.md`
