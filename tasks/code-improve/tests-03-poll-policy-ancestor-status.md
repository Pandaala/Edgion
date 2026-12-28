# IMPROVE-TESTS-03 — Wait for the expected policy ancestor status instead of sleeping

- **ID** IMPROVE-TESTS-03
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-tests/src/client/suites/status/edgion_backend_traffic_policy.rs:58-307`, `edgion-tests/src/client/suites/status/helpers.rs:149-178`

## Summary

Replace four unconditional one-second delays and single reads with the existing bounded status poller.

## Details

Each of the four EdgionBackendTrafficPolicy ancestor cases sleeps for one second before fetching status once. The harness awaits them sequentially. Controller publication can finish immediately or require additional dependency processing.

## Impact

An execution reaching all four sleeps spends four seconds waiting even with settled fixtures. A slower publication can fail the one-shot assertion. Actual end-to-end savings depend on convergence.

## Suggested fix

Reuse `wait_resource_status` with the sibling BackendTLS suite's 15-second convention inside the case timeout. Try immediately and preserve the last observation on failure. Evaluate each complete case predicate against one response. Avoid combining conditions from different generations.

## Acceptance and verification

- Retain the four case identities and fixtures. Preserve the exact two winner names with Accepted and ResolvedRefs, nonempty ancestor stamps and Gateway kind, A accepted versus B conflicted, and the B-only winner.
- Exercise immediately ready, delayed, persistently wrong and missing status. Verify transient fetch handling and useful deadline failure diagnostics. Run the registered `Status/EdgionBackendTrafficPolicy` suite locally and on Kubernetes where available.

## Notes

See `edgion-tests/src/client/suites/status/backend_tls/status_test.rs:12-22`. This task changes only the test observer. It does not authorize Controller delays or looser status checks.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
