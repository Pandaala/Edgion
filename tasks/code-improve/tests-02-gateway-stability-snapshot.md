# IMPROVE-TESTS-02 — Check Gateway Pod stability from a single Kubernetes list

- **ID** IMPROVE-TESTS-02
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-tests/k8s/scripts/run_k8s_integration.sh:1376-1396,1776,2051`

## Summary

Derive running and terminating Gateway counts from one Pod list per polling iteration.

## Details

`wait_gateway_stable` currently performs two `kubectl get pods` calls with identical selectors. If the first snapshot contains a running Pod and a terminating Pod, and the second is empty, the combined counts can incorrectly satisfy the stability predicate. Neither snapshot alone is stable.

## Impact

The loop doubles list traffic and can advance a restart check on inconsistent observations. Subsequent rollout and identity checks have separate responsibilities.

## Suggested fix

Issue one bounded list request per observation and use one checked jq projection to compute both counts from its items. Continue requiring at least one non-deleting Running Pod and zero deleting Pods. Handle command or parse errors explicitly. Keep namespace, selector, retry cadence, timeout diagnostics and independent identity/readiness checks.

## Acceptance and verification

- Exercise the production function with fake kubectl responses. Assert one JSON list per observation, failure on unreadable results and no early return for terminating, empty or pending-only sets.
- Include the mixed-then-empty sequence followed by a stable set. Preserve the final wide listing on timeout. Run `bash -n edgion-tests/k8s/scripts/run_k8s_integration.sh` and the relevant shell regressions.

## Notes

`edgion-tests/k8s/scripts/common/tests/run_k8s_dynamic_integration_test.sh:268` stubs this helper. That test alone does not establish production polling behavior.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
