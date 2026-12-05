---
name: wasm-request-worker-execution
description: Review scheduling and cold instance costs for operator-selected Wasm middleware.
knowledge_type: intentional-design
---

# Wasm execution on request workers

For gw-ext-03 the user accepted synchronous guest callbacks and on-demand
instance creation for operator-selected plugins with short callbacks. This
keeps the warm request path free of a separate executor handoff and allocates
instances as concurrent requests need them. An asynchronous guest execution
path and background pool replenishment were considered and deferred.

In the Gateway Wasm plugin, `run_request` calls `ModuleEntry::acquire`.
An empty idle pool takes the `new_vm` path, which obtains process admission,
instantiates the compiled module and runs guest initialization on the caller.
The lease calls Wasmtime exports synchronously. The epoch deadline terminates
over-budget guest execution with tick granularity. The configured hook budget
defaults to 100 ms and accepts up to 10,000 ms. Response-body callbacks use
the [reduced chunk budget](../regression-guards/request-execution-lifecycle.md).

Gateway startup defaults to available parallelism and enables work stealing.
Other workers can schedule ready tasks while one worker executes a guest.
Work stealing cannot preempt that call. With a single worker or enough
concurrent slow calls to occupy the available workers, unrelated traffic can
experience additional latency.

Source inspection established this scheduling behavior. No mixed-traffic
latency measurements were available for the decision. Revisit if plugins
come from untrusted tenants or ordinary-route p99 degrades under Wasm load.
Compare warm instances with cold bursts at the deployment's CPU quota and
worker count to identify whether callback CPU or initialization drives the delay.
