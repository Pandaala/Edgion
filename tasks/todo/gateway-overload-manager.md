# Shed new Gateway work under process memory pressure

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-11-23 | pending | feature | P2 | arch-02 |

## AI guide summary

Deferred for future planning. The initial proposal covers memory pressure
and admission of new HTTP and gRPC requests only. The thresholds below are
experiments to run when this task is scheduled.

## Scope and evidence

Track the deferred memory-pressure portion of arch-02. The Gateway can reject
new sockets at a configured connection count, and individual features bound
their own memory. The [HTTP request entry point](../../edgion-gateway/src/routes/http/proxy_http/mod.rs)
has no shared process-memory pressure decision. Memory demand can grow while
socket counts stay below the limit. The finding describes a possible OOM
consequence without measurements of an incident.

## Envoy guidance and field reports

- [Envoy's edge proxy guidance](https://www.envoyproxy.io/docs/envoy/latest/configuration/best_practices/edge)
  recommends overload protection alongside connection, buffer and timeout limits.
  [Envoy Gateway](https://gateway.envoyproxy.io/docs/tasks/operations/overload-manager/)
  sets a heap budget of 80% of a configured container memory limit. It starts
  reclaiming at 95% of that heap budget and rejects new HTTP requests at 98%.
  These percentages measure heap pressure. Calibrate cgroup thresholds separately.
- [Envoy #38718](https://github.com/envoyproxy/envoy/issues/38718) reports a
  gap between allocator and container usage that motivated cgroup monitoring.
  [Envoy #23843](https://github.com/envoyproxy/envoy/issues/23843) reports
  probe failures and restarts during shedding. Keep probes and metrics reachable.
- [Gateway discussion #8748](https://github.com/envoyproxy/gateway/discussions/8748)
  describes HTTP/2 connections keeping traffic on overloaded pods after scale-out.
  [Envoy #41492](https://github.com/envoyproxy/envoy/issues/41492) discusses
  persistent overload and restart loops. Defer connection draining, CPU triggers
  and automatic restarts beyond this task.

## Proposed first step

Follow the [Envoy overload manager](https://www.envoyproxy.io/docs/envoy/latest/configuration/operations/overload_manager/overload_manager)
split between periodic resource monitoring and admission of new work. Envoy
[publishes action state to workers](https://github.com/envoyproxy/envoy/blob/main/source/server/overload_manager_impl.cc).
Edgion needs one decision for HTTP traffic initially. Avoid a general action
registry, plugin reservations and per-request memory estimates.

- Start one shutdown-aware monitor in [start_auxiliary_services](../../edgion-gateway/src/cli/mod.rs).
  A proposed `runtime/overload.rs` owns sampling, hysteresis and one atomic
  shedding flag shared by all listeners. Keep filesystem reads off proxy workers.
- For a container deployment, evaluate [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory)
  usage against a finite limit at the same hierarchy level. Account for visible
  ancestor limits. This includes other processes in the group. A process-only
  RSS signal would need a separate explicit process limit. Do not infer one
  from host RAM, request counts or a plugin budget.
- Start disabled. Exercise 250 ms samples, entry at 90% and recovery at 80%
  as test candidates, pending load measurements. With no usable limit or
  initial sample, admit work. Bound retention of the last state on read
  failures and test expiration so a failed monitor cannot leave admission closed.
- Read the flag once in [request_filter](../../edgion-gateway/src/routes/http/proxy_http/pg_request_filter.rs)
  after metadata, local ACME handling and SNI validation, before route dispatch,
  ordinary plugins or body capture. Preserve early request IDs and protocol
  classification. [new_ctx](../../edgion-gateway/src/routes/http/proxy_http/pg_new_ctx.rs)
  runs for each request. Use the existing context diagnostics for a refusal,
  with no sampler, memory counter or timer on the context.
- Use [end_response_503](../../edgion-gateway/src/runtime/server/error_response.rs)
  for HTTP 503 and gRPC UNAVAILABLE (14), including the gRPC-Web bridge.
  Preserve one terminal access log. Leave admitted exchanges, streams, admin
  and health services running. Periodic sampling cannot guarantee an RSS cap
  or prevent a burst between samples.

## Work and acceptance

- Define a process memory signal and budget, including behavior when the
  signal is unavailable with a supported allocator or deployment.
- Specify entry and recovery thresholds and the new work to reject under
  pressure. Start at existing Edgion admission hooks. Identify a concrete
  transport requirement before proposing a Pingora change.
- Verify transitions with deterministic pressure samples, including recovery
  and unavailable samples. Verify affected clients' admission outcomes and
  the treatment of existing exchanges, with no per-request memory sampling.

The project [declined a fixed HTTP request ceiling](../../skills/04-review/listeners/intentional-design/http-request-concurrency.md).
Preserve the existing feature budgets and live socket accounting.

### Mixed-load validation

Use the existing integration topology to compare measured memory and throughput
with the [plugin limits](../../skills/01-architecture/02-gateway/00-overview.md#plugin-working-memory)
and [gRPC peak estimates](../../skills/04-review/h2-grpc/regression-guards/grpc-json-transcoder-admission-and-outcomes.md#memory-and-time-ledger).

- [ ] Run bounded bursts and sustained traffic with small and near-limit requests,
  GraphQL parsing, delayed unary RPCs, two long-lived HTTP/2 streams and slow
  readers. Include cancellations and configuration reloads.
- [ ] Keep inputs fixed while varying concurrency and container memory limits.
  Record hardware, allocator, worker count, offered load, throughput, tail latency,
  deadline misses, peak RSS, cgroup usage and time spent rejecting requests.
  Distinguish memory refusals from CPU contention, upstream delays and quota
  failures. Keep request data out of diagnostics.
- [ ] Verify progress of admitted streams, effects on ordinary HTTP, recovery after
  the load subsides and continuous access to probes and metrics. Document commands
  to reproduce the runs and explain the uncertainty in any proposed thresholds.
