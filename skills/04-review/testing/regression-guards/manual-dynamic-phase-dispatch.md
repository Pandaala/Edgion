---
name: manual-dynamic-phase-dispatch
description: Check explicit test_client phase selection independently of automatic dynamic scenarios.
knowledge_type: regression-guards
---

# Manual dynamic phase dispatch

## Conclusion and scope

For a [manually selectable phase](../../../05-testing/01-integration-testing.md#adding-a-dynamic-scenario),
check the explicit `-r/-i --phase` dispatch separately from the automatic scenario.
For `EdgionPlugins/RateLimitLocalDynamic`, each named phase selects one suite.
Missing-key Allow expects 200, a zero interval expects 500, and missing-key Deny expects 429.

## Rationale and evidence

[test_client](../../../../edgion-tests/src/client/test_client.rs) passes `Cli.phase` to
`add_suites_for_suite`. The missing `invalid` arm previously registered both initial
and update suites, so a correct 500 failed twice. `rate_limit_local_manual_suites`
now resolves named phases through the [scenario's factories](../../../../edgion-tests/src/client/dynamic/scenarios/rate_limit_local_dynamic.rs).
Only absent or unknown phases retain the initial-plus-update fallback.
Automatic execution still bypasses manual dispatch.

## Verification and re-evaluation

`cargo test -p edgion-tests --bin test_client rate_limit_local_manual_phase` checks
suite count and case identity for all three phases and both fallback paths without
network access. This test passed. On a local Gateway, each manual phase passed
with its single case (200, 500, 429 respectively). After a separate successful
`--dynamic-scenario RateLimitLocalDynamic` run, the initial probe returned 200,
confirming [scenario restoration](dynamic-scenario-state-restoration.md).
Recheck when adding or renaming phases, changing the
fallback, or changing the scenario factory lookup.

## Resolution references

- gw-plugin-04 R4 (`rate-limit-local-manual-invalid-phase`) — fixed manual selection
  for [zero interval rejection](../../rate-limit/regression-guards/local-interval-validation.md).
