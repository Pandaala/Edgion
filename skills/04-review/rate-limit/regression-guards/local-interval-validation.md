---
name: local-interval-validation
description: Review nonzero RateLimitLocal interval validation in Controller and Gateway.
knowledge_type: regression-guards
---

# Positive local rate limit intervals

## Conclusion and scope

Enabled RateLimitLocal entries require a positive total `interval`. In
`edgion-resources/src/resources/edgion_plugins/plugin_configs/rate_limit_local.rs`,
`RateLimitLocalConfig::check_fields` checks the parsed duration before
`validate_and_compile` stores `interval_duration`. Controller validation and
Gateway preparse both reach this check via `EdgionPlugin::validation_error`.

## Rationale and evidence

Syntax alone permitted zero. With a zero interval Pingora 9eb88ed resets on
every serial observation. A standalone probe returned 1 six times for one key,
preventing quota exhaustion and the Continue overflow signal.

## Alternatives and limits

Keep the shared duration grammar unchanged. Positive sub-second totals remain
valid. A one-second floor cannot eliminate the stale-clock race tracked in
[pmisc-01](../../../../tasks/block/pmisc-01-rate-limit-local-pingora-rate-reset-assert.md).

## Verification and re-evaluation

`cargo test -p edgion-resources --lib rate_limit_local` passed 47 tests,
including `interval_requires_a_positive_total_duration` for zero, mixed
and positive durations through both validation paths.

Nine local Gateway integration cases passed. Two consecutive runs of
`RateLimitLocalDynamic` observed missing-key Allow (200), invalid zero interval
(500), repaired Deny (429) and restored Allow (200). A temporary fixture
without the repair YAML produced the expected apply error after the invalid
phase and restored 200. These runs used a local loopback backend override.
They did not exercise a live Kubernetes cluster or reproduce the Pingora race.

Recheck when the duration resolution, plugin validation entry points or rate
backend changes.

## Resolution references

- gw-plugin-04 — zero-duration validation fixed. See the
  [fixed-window decision](../intentional-design/local-fixed-window.md).
