# ARCH-001 Share ordinary Route attachment transitions

P2 architecture debt, ctrl-proc-05, f7025a31e. Scope is the five Gateway API Route handlers in the Controller, including experimental resources.

## Evidence and alternative

Changing parent cleanup requires coordinating http_route.rs:177,312,319,350, grpc_route.rs:165,250,257,287, tcp_route.rs and udp_route.rs:130,170,177,191 and tls_route.rs:82,158,165,179. Each knows how to sequence early registration, final index replacement and cleanup. handlers/mod.rs:78–120 already owns individual operations. context.rs:145 merges accepted-pair deltas with dropped parents. The remaining duplication is the obligation to compose those operations correctly. This is a change cost, not proof of a present failure in these handlers.

Do not install all dependencies at the end of successful parse. Between a first read of a missing Gateway and registration, publication may collect no owner. An identical later Gateway publication is deliberately silent. Waiting for a later resync is not a convergence guarantee. Conversely dropping the old parent before counts change could wake its worker too early. The workqueue may coalesce delete and recreate into one apply.

## Bounded design

Keep the current index, tracker, worker, HandlerContext and call phases. Extend existing handlers/mod.rs helpers with a narrow ordinary-Route API accepting the validated kind, existing Route index identity (namespace defaulted to default, plus name) and parent slice. A small borrowed argument group is sufficient if it removes repeated key construction. No global transaction or implicit Drop work.

1. At each existing eligible parse point subscribe to new Gateway parents before snapshot reads without removing old parents. Keep invalid-source, multi-rule, delegation and rejection checks in each handler. Do not register an unpublished rejected first generation.
2. After status computes accepted attachments, combine exact replacement and existing requeue_changed_gateways in one awaited operation at on_change. Preserve the union of accepted-pair deltas and dropped parents. Snapshot previous policy inputs before the first registration as processor.rs:650–658 already does.
3. On deletion remove counts and parent index membership and dispatch the affected set at the existing phase, preserving handler-specific cleanup order. For HTTPRoute and GRPCRoute keep the split exactly as today. Remove parent index membership, clean up delegation and dispatch same-kind notifications, then remove tracked counts and dispatch Gateway keys. Never combine both removals ahead of delegation. Preserve pre-publication withdrawal and early-exit flushes in processor.rs:852,933. Keep EdgionTls and EdgionAcme on their own early replacement path.
4. Return owned keys before scheduling. No lock across await, no waiting on another kind, no second queue, no retries, new logging or serialized state.

Pilot TCP and UDP together, then TLS, then the delegating kinds. Retain explicit calls where a common helper cannot preserve ordering. Compare old and new scheduled key sets and status after each step. Require the tests in INDEX and the handler-requeue mandatory rule, reference-grant registration guard and btp-section-key-requeue-gap guard. Preserve raw versus published reads, dropped parents, negative subscriptions and stable forwarding edges. A helper does not enforce coverage by itself. Test all five handlers at actual worker boundaries.
