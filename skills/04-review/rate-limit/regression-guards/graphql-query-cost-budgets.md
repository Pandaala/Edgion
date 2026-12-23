---
name: graphql-query-cost-budgets
description: Review GraphqlRateLimit parsing, conservative cost rules, bounded admission and shared Redis enforcement.
knowledge_type: regression-guards
---

# GraphQL query-cost budgets

## Conclusion and scope

GraphqlRateLimitConfig owns a static SDL cost model and explicit Redis budgets.
The Resources pure compiler serves Controller validation and Gateway compilation;
the Gateway does not trust Controller acceptance. Costs flow through
RateLimitRedis::run_request_with_costs and its canonical RedisRateLimiter/key
composition, entry scope, timeout, headers and failure policy. GraphQL defaults
Redis failure to Deny without changing ordinary RateLimitRedis's accepted Allow.

The supported scope is early global/Gateway/route request-stage query/mutation
admission. Subscription execution, caches, REST conversion,
ES DSL and SQL are outside the cost feature. Operation routing is a separate
HTTPRoute-only GraphqlOperationRouter plugin sharing the canonical bounded
frontend in edgion-resources/src/graphql_request and Gateway common/graphql_request. The cost is a trusted-chain snapshot:
operators must put authentication and all request rewrites before the plugin,
and later plugins/route/backend filters must not change the admitted operation.
There is no final-forwarding mutation seal. Entry conditions and policy masks
can skip the entire plugin; this is an explicit deployment boundary.

## Rationale and evidence

- [Supported configuration and cost semantics](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/graphql-rate-limit.md)
- [Pure model](../../../../edgion-resources/src/graphql_cost/mod.rs)
- [Typed configuration](../../../../edgion-resources/src/resources/edgion_plugins/plugin_configs/graphql_rate_limit.rs)
- [Gateway admission](../../../../edgion-gateway/src/plugins/http/graphql_rate_limit/plugin.rs)
- [Canonical weighted limiter](../../../../edgion-gateway/src/plugins/http/rate_limit_redis/plugin.rs)
- [Body rules](../../../../AGENTS.md) and
  [lazy materialization](../../http-body/regression-guards/request-body-gate-lazy-materialization.md)

GET borrows the current URI query and bounds encoded bytes before copying;
POST rejects a nonempty URI query. Strict duplicate detection and bounded JSON
parsing precede GraphQL parsing. No query/JSON/CST state survives the Redis await.
The canonical request BodyStorage owns capture; response streaming is unaffected.

Each concrete object applies the maximum complete applicable interface/concrete
field charge, using concrete argument defaults. Selection cost takes the maximum
across possible concrete objects. Covariant runtime possibilities remain separate
from static fragment-validity context. These rules prevent changing a fragment's
spelling from selecting a cheaper rule. Repeated selections and skip/include
branches are conservatively counted; cost units do not measure actual resolver CPU.

## Optional list estimates

res4-03 (P3 improvement, implemented) identified a documented estimate that
counted children once even when the SDL returned a list. The budget still
applied, but nested results could cost much more to resolve. GraphqlRateLimit
and [GraphqlGuard](graphql-guard-selected-shape.md) now share the optional
`defaultListSize` setting. Omission or null keeps the one-item estimate.
Enabling a larger estimate is an operator decision because it compounds and
can change both admission and Redis debits. Guard requires costing for a
numeric setting. Neither plugin infers actual cardinality from SDL or argument names.

[`with_default_list_size`](../../../../edgion-resources/src/graphql_cost/mod.rs)
validates 1..=1,000,000 and binds a factor per concrete field from its list
wrapper count. [Evaluation::field](../../../../edgion-resources/src/graphql_cost/request.rs)
uses it only when no concrete or interface rule applies. Each list layer
multiplies child cost, including two layers for `[[T]]`. A fixed-weight rule
also overrides the fallback. Leaves have zero child cost. Oversized factors
saturate only in the compiled model. With positive children, checked multiply
and addition reject overflow or excess cost before any report or debit.
An unselected field or an overridden fallback cannot reject the query.

Recheck changes to TypeRef wrappers, candidate precedence, root quotas, or
measurement limits against the [cost tests](../../../../edgion-resources/tests/unit/graphql_cost/mod_test.rs)
and [shared config tests](../../../../edgion-resources/tests/unit/resources/edgion_plugins/plugin_configs/graphql_guard_test.rs).
`cargo test -p edgion-resources --lib graphql` passed 88 tests for this change,
including nested cost 4 versus 112, explicit overrides, transport round trips,
and enforcement versus measurement. The [dynamic scenario](../../../../edgion-tests/integration/conf/EdgionPlugins/GraphqlRateLimit/DynamicTest/README.md)
checks replacement and removal of the setting through the remaining Redis budget.

## Limits and re-evaluation

The additional SDL and Astra reviews identified P2 ineffective leaf multipliers:
scalar/enum return fields, including list wrappers, have zero child cost, so
the approved formula cannot charge their pagination amount. The shared compiler
now rejects nonempty multipliers unless the return named type is composite
(object/interface/union), using the same predicate as evaluation. Scalar/enum
resolvers require conservative fixed weights; no per-item leaf charge is implied.
Review changes to this check, wrappers, interface rule applicability or the formula
against both leaf rejection and retained composite/fixed-weight charging tests.

The pinned Apollo0.8.7/Rowan0.16.1 parser allocation ledger uses lexical preflight,
4096 native tokens,256-byte nontrivia tokens,64 native recursion, bounded JSON and
model cardinalities and 32768 evaluation work steps. The Gateway evaluates each request
independently after bounded materialization. Input and parser limits apply to
both GET and POST. RestToGraphql validates the bounded generated envelope.
The [memory ownership contract](../../plugin-runtime/regression-guards/plugin-working-memory.md)
does not assign a process-wide parser quota.
Frontend selection and cost evaluation
carry one work counter without resetting it; parsed variables and CST metadata
are borrowed from one owner. The conservative 96 MiB per evaluation excludes shared BodyStorage,
compiled schema generations and allocator-wide RSS. Parser upgrades, cloning
variables/CST subtrees, retaining error diagnostics, collecting expanded fragments
or retaining parsed data across Redis require renewed resource review.

The Apollo 0.8.7 upgrade received a renewed source-based resource review. Only
lexer Unicode states and the unused StringValue decoding helper changed; grammar,
CST construction and Rowan ownership are unchanged. Unicode state uses bounded
scalars and saturation, and preflight still limits raw token bytes before CST
allocation. Current consumers never call the decoded StringValue conversion, so
there is no additional decoded-string owner. The existing 96 MiB estimate remains
conservative design evidence, not a new heap measurement or a proved hard cap.
Regression coverage pins Unicode escape acceptance, invalid-scalar rejection,
256/257-byte raw-token boundaries and distinct raw safelist spellings.

Schema/rule/representation mutations, executable extension support, downstream
query sealing and new budget transaction promises require independent review.
Debit of the query cost is atomic within [each quota](redis-named-quotas.md).
Retries and backend failure do not refund the early charge. Missing all key
sources denies; partial-missing
composition and4096-byte key truncation retain canonical limiter semantics.

## Verification

The original task design, review and implementation artifacts are no longer
present in the current tree. The results below are retained historical summaries,
not fresh verification; their original commands and report locations are unavailable
from those artifacts. Maintained regression coverage lives in the
[cost-model tests](../../../../edgion-resources/tests/unit/graphql_cost/mod_test.rs),
[Gateway admission tests](../../../../edgion-gateway/tests/unit/plugins/http/graphql_rate_limit/plugin_test.rs)
and [dynamic integration scenario](../../../../edgion-tests/integration/conf/EdgionPlugins/GraphqlRateLimit/DynamicTest/README.md).

The P2 leaf-multiplier correction passed fresh independent plan and final reviews
on 2026-10-07. The rejection/configuration tests failed before the guard and passed
after it. Current focused results: Resources14, Gateway4 and harness23 tests;
workspace check, warning-free final Clippy, format and project guards passed.
Canonical real-Redis integration passed35 static cases and all6 dynamic phases,
including leaf-invalid replacement (Accepted=False and fixed500) and recovery
at cost16. Final metrics/unknown-field/requeue/residue gates passed. No full Cargo
tests ran, and this correction does not establish a new parser heap proof.

Fresh implementation verification passed on 2026-10-07: 11 Resources GraphQL
tests, 3 Gateway GraphQL tests, 19 ordinary Redis limiter regressions, 23 harness
registration checks and 40 CRD/stage guards. Full workspace check and Clippy,
format, documentation and project guards passed. The real-Redis integration
runner passed 35 static cases and all four dynamic phases, including invalid
configuration replacement, recovery and changed costs. Final residue validation
found no retained resource handles. A trusted URI rewrite adds the current GET
query from an entry with no parameters; costing and exact upstream query replay
both pass, while duplicate GET parameters remain rejected.

Fresh independent implementation review passed with LGTM on 2026-10-07;
the reviewer verified original rules, current code, knowledge and fresh logs.
This is historical evidence. The subsequent user-requested SDL and Astra
reviews both returned IssuesFound for the subsequently corrected leaf configuration;
both freshly passed 11 Resources GraphQL tests, but neither independently
proved the complete parser allocation ledger or measured peak heap.
The concurrent Redis case now offers eight requests against a quota for two.
Only the business quota should reject a valid request when storage is available.
Full cargo test --all was not run.

Two independent specification reviews passed on 2026-10-07 after concrete fixes to
GET allocation order, abstract rule maxima, partial key-miss semantics and POST
query ambiguity. This design evidence does not claim implementation test success.

## Resolution references

- 11-graphql-support: feature scope narrowed by user to Kong-like query-cost
  budgets on 2026-10-07. Operation routing remains outside the implemented
  feature scope. Its former pending task record is no longer present in the
  current tree; this does not establish implementation or dismissal.
- P2 ineffective leaf multipliers: diagnosed by two independent additional
  reviews; corrected in the existing shared compiler without changing the cost
  formula. Correction verification is summarized in the historical results above;
  historical feature checks do not establish that this boundary was covered.

## Completed estimates and debit outcomes

GraphqlRateLimit logs completed cost through its existing PluginLog and optionally
queues X-Graphql-Query-Cost with showQueryCost. That is the same scalar passed into
the shared weighted limiter's total quota; root quotas receive bounded computed
charges. Capacity/dependency rejection may occur without a debit.
Never treat this header/log as a receipt or emit a partial/saturated estimate after
failed evaluation. Guard-only measurement does not relax Redis quota enforcement.

## Standard SDL metadata boundary

The shared cold compiler validates and discards only nonrepeatable @deprecated
on field/argument/input-field/enum-value definitions and @specifiedBy on custom
scalar definitions. It enforces standard constant String arguments and required
input deprecation restrictions; built-in scalar redefinitions remain invalid.
Metadata has no retained model/runtime state, cost effect or outbound URL fetch.
Other directive locations, unknown directives, definitions and extensions remain
rejected. Review additions against the metadata location/type/repetition tests
and unchanged cost comparisons, preserving the parser/token/model budgets.

## Independent root-budget boundary

Optional rootQuotas bind actual SDL query/mutation root coordinates at cold
construction and use canonical named Redis quotas. The existing traversal returns
one Copy total plus15 fixed scalar slots. Record only complete depth1 field charges
once child maxima finish; fragments preserve depth and deeper occurrences of the
same type are excluded. Same-coordinate slots may charge different identities.
Repeated aliases/spreads accumulate conservatively; base operation cost belongs
only to total. Shared query/mutation root objects intentionally share coordinate
budgets. Preserve one monotonic Work budget, existing hard caps and release of parsed owners
before Redis. No nested/abstract quota generalization or new parsing cache follows.

Total and active root capacity checks precede all Redis work. Absent roots skip
identity resolution and debit. Total is checked first, followed by roots in order;
later denial retains earlier total debit. Numeric cost visibility is not a debit
receipt. See [named quota ownership](redis-named-quotas.md).

## Canonical body admission freeze

Successful canonical GraphQL evaluation now calls the existing RequestBodyState
mutation freeze, preserving the inspected body and propagating refusal to a
subsequently installed bodyless replay owner. Guard measure mode also freezes
a successfully inspected body. Failed or skipped evaluation does not freeze.
Later body mutation through DSL/ProxyRewrite/Wasm or REST adaptation is refused;
multiple adapters before inspection remain allowed. Query/URI/method/header
changes still require the documented trusted-chain ordering. See the
[adapter/body ownership contract](../../http-body/regression-guards/rest-to-graphql-request-adaptation.md).

## Cold cost-rule identity

ARCH-053 retains cold-resolved rule identity on each private SDL field as an
optional one-based NonZeroU16 index into the same CompiledGraphqlCost generation's
bounded rule vector. Cold validation attaches the index only after validating the
rule and rejects duplicate coordinates. All 256 supported rules remain usable.
Runtime borrows the actual concrete field followed by matching fields on its
declared interfaces, without rebuilding owned Type.field coordinates. Missing
interface fields and absent slots are misses; a populated out-of-range index
rejects instead of silently default charging. Every candidate still consumes its
original Work step, including misses, before multiplier/root accounting.

Schema and rules have one immutable owner; there is no expanded applicability
matrix, replicated interface rule or request cache. The optional field slots add
bounded per-generation storage under the existing field cap. The parser's
per-evaluation estimate excludes compiled generations; this refactor establishes
neither a process-wide schema-memory bound nor measured latency, heap or RSS gains.
The remaining frontend/name/argument allocations are outside this change.

The cost-model tests cover empty/sparse and missing-interface lookups, duplicates,
the 256th rule, independent generations, corrupt-index rejection, and exact
near-exhausted Work thresholds, alongside existing complete-charge maxima,
concrete defaults, covariance, variable and root regressions. Re-evaluate changes
to field/rule ownership, index representation, candidate ordering or rule bounds
against these tests and the unchanged canonical Gateway admission/Redis lifetime
contracts. Fresh command results belong to the implementation record.
