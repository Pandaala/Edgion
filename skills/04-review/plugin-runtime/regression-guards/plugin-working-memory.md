---
name: plugin-working-memory
description: Review process-wide plugin working memory, staged conversion and response progress.
knowledge_type: regression-guards
---

# Plugin working memory

## Conclusion and scope

`gw-plugin2-01` replaced hard-coded process concurrency gates for GraphQL and
GrpcJsonTranscoder. Two slow RPCs or four evaluations waiting for body reads
could reject new work before conversion. Preserve [bounded body ownership](../../../../AGENTS.md#http-body-handling-invariants)
and [one process budget](../../../01-architecture/02-gateway/00-overview.md#plugin-working-memory)
across routes and configuration generations.

## Rationale and evidence

[Startup configuration](../../../../edgion-gateway/src/plugins/resource_budget.rs)
validates sizes before publishing once. Each lease charges category then total
using the same [checked counter](../../../../edgion-gateway/src/capacity.rs) as
BodyStorage with independent balances. A failed second charge rolls back the
first. A new request cannot wait for either counter. Both refusal paths use
the plugin's existing 503 and static log decision.

- [GraphQL](../../rate-limit/regression-guards/graphql-query-cost-budgets.md)
  charges after a successful body read and releases before publication or Redis.
  Retaining a parser between policies would require accounting for a new lifetime.
- [gRPC JSON](../../h2-grpc/regression-guards/grpc-json-transcoder-admission-and-outcomes.md#memory-and-time-ledger)
  keeps a smaller charge across upstream waits. Deduct one workspace from both
  total and gRPC ceilings once at startup. A complete response conversion takes
  that workspace or reserves additional shared bytes. If both are busy, only
  already admitted exchanges may wait for protected capacity, with at most one
  waiter per exchange and no extension of the existing deadline. A holder does
  synchronous work only. No new retry or unbounded allocation follows dispatch.

## Limits and verification

The protected workspace costs 26 MiB of admission headroom even on an idle
Gateway. These estimates do not bound RSS or guarantee category fairness.
BodyStorage, Wasm, AI conversion and mirror accounting have separate scopes.
Changing message caps, parser dependencies, callback batching, retained output
ownership, the number of concurrent processors per request or hot-reload
semantics requires a fresh peak and progress analysis.

The Gateway library run with filters `capacity::tests`, `plugins::resource_budget`,
`request_body::`, `cli::config::`, `grpc_json_transcoder` and `graphql` passed
280 tests. These include a third exchange with two open plans, a fifth
GraphQL evaluation, storage errors before admission, output ownership and
deadline/cancellation cleanup. Use `transcoder_unary_during_two_streams`
to check cross-route progress in the integration harness.
