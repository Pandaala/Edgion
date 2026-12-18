# Size GraphQL working memory by bounded evaluation cost

## Meta

| Created | Status | Type | Priority | Source |
| --- | --- | --- | --- | --- |
| 2026-12-18 | pending | refactor | P1 | Gateway plugin resource budgets, phase 2 (02) |

## AI guide summary

Determine whether small GraphQL operations can use less than the current 96 MiB conservative allowance without admitting an unbounded parser or retaining an AST across policies.

## Scope and evidence

Trace [transport admission](../../../edgion-gateway/src/plugins/http/common/graphql_request.rs), [REST adaptation](../../../edgion-gateway/src/plugins/http/rest_to_graphql/mod.rs) and the [parser ledger](../../../skills/04-review/rate-limit/regression-guards/graphql-query-cost-budgets.md). At the default 512 MiB total, 26 MiB is protected and five 96 MiB evaluations fit when idle. Envelope length alone does not bound expansion.

This task can start from the [phase-one contract](../../../skills/04-review/plugin-runtime/regression-guards/plugin-working-memory.md) independently. Recheck the [shared budget](../../../edgion-gateway/src/plugins/resource_budget.rs) against the current tree before changing any common fields.

## Work and acceptance

- [ ] Measure simple GET, POST, fragment-heavy queries, variables, malformed inputs and REST-generated envelopes. Account for lexer, CST, JSON, selection, cost evaluation and simultaneous temporary owners. Separate allocation peaks from process RSS.
- [ ] Derive a conservative charge before allocation. Include any preflight cost and retain the full bound for uncertain cases. Preserve the work counter, token and depth caps, freeze, proof generation and independent policy execution. Keep the lease outside body and Redis I/O.
- [ ] Test mixed sizes, classification boundaries, refusal before parsing, panic cleanup and concurrent capacity reuse. Compare throughput and busy responses under the same budget. Ship a smaller charge only with a supported bound, otherwise document the limiting case. Cover all five GraphQL consumers.

For behavior changes, add regression tests in the owning crate and update the operator guides in both languages. Preserve the existing access-log and redaction rules.
