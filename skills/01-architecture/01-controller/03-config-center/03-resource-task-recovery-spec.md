---
name: controller-resource-task-recovery
description: Failure and recovery contract for required resource tasks in each Controller configuration backend.
---

# Controller resource task supervision and recovery

## Fault boundary

A serving configuration generation promises a working processor for every required
resource kind. Unexpected completion of one required kind task or its serial
worker invalidates that generation. Successful task return, task error and panic
all end the generation if it still owns the work. A pending task does not establish
forward progress. A normal resource event, relist or recoverable watch error keeps
the semantics of its source.

## Task ownership and recovery

- Observe worker completion while waiting for source events, including an idle
  source. Observe required kind tasks from their launch, across initialization
  barriers and while serving. Retain one queue and one worker per kind.
- Withdraw the failed service. Cancel and drain its descendants before resetting
  runtime stores. Publish a successor only after its own initialization completes.
  Do not restart a worker over partially applied state.
- Reuse the Controller's Kubernetes failure budget for resource-generation
  recovery. The first ten consecutive failures allow retries with delays of
  2, 4, 8, 16, 32 and then 64 seconds. The eleventh triggers global graceful
  shutdown. Five minutes served after readiness resets the counter before
  counting a new failure. Time spent initializing or draining is excluded.
- FileSystem and etcd retain fail-fast first startup. Once the service has
  reached ready, an error while initializing a replacement consumes the same
  recovery budget. When that budget is exhausted, the lifecycle returns an
  error to the Controller CLI. The CLI requests shutdown and retains the error
  through service drain so the binary exits with status 1. Operator-requested
  shutdown with a clean drain exits with status 0. The configured readiness
  deadline still bounds initialization.
- Normal process shutdown takes precedence over a racing task exit. In a
  leader-only lifecycle, demotion withdraws the generation and returns it to
  the leadership gate. Local backoff must be interruptible and must not admit
  a successor that no longer owns leadership. Kubernetes all-serve retains
  its existing serving behavior on leadership transitions.

## Kubernetes generation publication

Both HA modes serialize first publication and withdrawal for each resource
generation. When the supervisor observes a required task exit, it retires the
generation before logging, cancelling siblings, or waiting for their cleanup.
Retirement is terminal. A queued caches-ready event cannot open registration,
publish the retired server or start leader jobs. Readiness and new ConfigSync
RPC admission consult the same publication state throughout drain.

The first successful publication starts the stable-run clock. The first
retirement stops it. Repeated cleanup preserves that result. Required-task
failure consumes the ordinary failure budget while leadership is retained.
Leader-only demotion still fences streams with the term token, and lease loss
alone keeps an all-serve replica available. Runtime reset and successor startup
wait for the old generation's descendants to finish.

Exercise both HA modes with a required task exiting while a sibling is held
in cleanup, before and after first publication. Reject late publication and
new admissions throughout that interval. A generation serving for 299 seconds
and draining for two seconds retains its prior failure count.

## Operator signal

Emit the label-free `edgion_controller_resource_task_panics_total` counter and
the structured ERROR event `resource_task_panic` for each panicking required
resource task. Record once at the task that panicked. Propagated
failures, orderly returns and cancellation do not increment the counter.
Identify `backend`, `task_role` and `kind` in the structured event.
Exclude object names, raw panic payloads and configuration values. The process
panic hook retains source location and backtrace while redacting the scoped
payload. The opt-in `EdgionControllerResourceTaskPanic` warning can fire even
after the generation recovered. Logs cover failures between scrapes.

## Acceptance

Exercise worker failure with no subsequent input, kind failure during startup
and serving, readiness withdrawal, old-generation drain, successful replacement,
replacement initialization failure, failure-budget exhaustion, shutdown during
backoff and leadership loss. Verify both panic signals distinguish unwinding
from cancellation and allow an operator to detect a first observed panic.
