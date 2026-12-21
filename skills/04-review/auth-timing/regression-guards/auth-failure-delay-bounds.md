---
name: auth-failure-delay-bounds
description: Check the opt-in HTTP authentication failure delay in plugin validation, Kubernetes admission and the Gateway timer.
knowledge_type: regression-guards
---

# Authentication failure delay bounds

## Conclusion and scope

The request plugin field `config.authFailureDelayMs` accepts 0 through 5000 ms
inclusive. ForwardAuth uses `config.decision.authFailureDelayMs`. Omission and
zero skip the timer. This bounds the extra wait on existing denial paths only.
It leaves authentication service timeouts, success paths and error mapping intact.

## Rationale and evidence

Originally an unchecked `u64` reached the [single delay helper](../mandatory-design/shared-apply-auth-failure-delay.md).
A value of 300000 could retain request state for five minutes before a denial.
The chosen 5000 ms ceiling limits that cost per call. Parallel failures can still
accumulate. Use rate limiting before authentication to bound request rates.

- The EdgionPlugins CRD declares the same bounds at both paths and preserves
  the other decision fields. A Kubernetes admission rejection leaves the
  prior object unchanged, even when editing a disabled entry.
- For typed configurations, all nine plugin validators share
  `plugin_configs::validate_auth_failure_delay`. Controller validation reports
  `Accepted=False` for an enabled invalid entry. Gateway compilation independently
  validates the effective configuration and seals invalid entries with the
  existing fail-closed gate. Disabled typed entries stay inert at this layer.
- `apply_auth_failure_delay` also limits direct calls to the same
  `MAX_AUTH_FAILURE_DELAY_MS`. This fallback never makes an oversized
  configuration valid.

## Verification and re-evaluation

The resource test `auth_failure_delay_bounds_apply_to_all_enabled_auth_plugins`
passed for omitted, zero, 1, 5000, 5001 and maximum unsigned values, including
disabled entries. `auth_failure_delay_crd_bounds_match_the_shared_limit` passed
for both CRD locations. Gateway tests passed for the paused-clock bound and
fail-closed compilation of BasicAuth and ForwardAuth. The local BasicAuth,
KeyAuth and ForwardAuth suites passed, including 59 static cases in total.
BasicAuthDynamic passed after changing the omitted delay to 300 ms. No live
Kubernetes admission test was run.

Recheck when adding a delay consumer, changing admission or replacing the
fixed wait with a deadline measured from request start.

## Resolution references

- res3-06 — fixed the unbounded opt-in failure delay.
