---
name: plugin-working-memory
description: Review request-local GraphQL and gRPC limits and independent process-wide storage admission.
knowledge_type: regression-guards
---

# Plugin working memory

The fixed concurrency gates from `gw-plugin2-01` and the subsequent shared
reservation policy both rejected requests based on work in other exchanges.
The current [Gateway design](../../../01-architecture/02-gateway/00-overview.md#plugin-working-memory)
keeps the following limits without charging estimated heap peaks on each call.

- [GraphQL](../../rate-limit/regression-guards/graphql-query-cost-budgets.md)
  bounds input, parser depth, tokens, selection and evaluation work. The REST
  adapter validates the constructed envelope before publishing it. A storage
  capacity failure still maps to 503. Redis cost quotas are independent.
- [gRPC JSON](../../h2-grpc/regression-guards/grpc-json-transcoder-admission-and-outcomes.md#memory-and-time-ledger)
  requires successful publication through the process-wide request-body
  storage budget before installing a plan, including a bodyless GET. The
  [output owner](../../../../edgion-gateway/src/plugins/http/grpc_json_transcoder/budget.rs)
  charges actual Vec capacity to that exchange until the last Bytes reference
  drops. No response callback waits for another exchange to release scratch.

Concurrent parser and conversion allocations can add up. BodyStorage accounts
for its own payloads and captures only. The project deferred
[memory-pressure shedding](../../listeners/intentional-design/http-request-concurrency.md#memory-pressure).
Revisit peak estimates when changing
dependencies, shape limits, batching or retained ownership.

Exercise concurrent RPC plans and storage refusal in
[plugin tests](../../../../edgion-gateway/tests/unit/plugins/http/grpc_json_transcoder/plugin_test.rs),
last-reference release in [output tests](../../../../edgion-gateway/tests/unit/plugins/http/grpc_json_transcoder/budget_test.rs)
and parser failures, proof lifetime and independent policies in
[GraphQL tests](../../../../edgion-gateway/tests/unit/plugins/http/common/graphql_request_test.rs).
