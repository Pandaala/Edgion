# IMPROVE-CONTROLLER-01 — Reuse GRPCRoute static validation results across rule checks

- **ID** IMPROVE-CONTROLLER-01
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/grpc_route.rs:325-350,636-753`

## Summary

Compute static rule invalidity once per stable validation phase and reuse it in plugin scope checks.

## Details

`backend_route_wide_scope_errors` and `find_controller_invalid_rule_indices_with` each compute invalid indices before walking rules. For each eligible rule `backend_plugin_scope_invalid_reason` constructs extension references and calls `find_invalid_rule_indices` over the whole route again. Status explanation has another per-rule caller.

## Impact

For N eligible rules, a single scope pass can repeat N scans of N rules on the serial GRPCRoute worker. Avoiding those scans does not remove every nested traversal, particularly authored-field filtering.

## Suggested fix

Pass static membership or a per-phase view through the three callers. Keep static invalidity separate from delegation and plugin-derived failures. Reuse extension references only over the same immutable route. Preserve receipt registration before the static-invalid return, error priority, route-wide WAF and RequestId handling, sorted invalid indices and valid siblings.

## Acceptance and verification

- Run `cargo test -p edgion-controller --lib grpc_route`. Cover a mixed route with static, delegation and backend-scope errors, then correct it and verify requeues, status and published indices.
- Compare one-rule and many-rule cases with test-only scan counts or a focused benchmark. Static scans per phase should stay constant. Keep the existing worker, queue and publication order.

## Notes

See `skills/04-review/routing/regression-guards/backendref-upstream-jump-plugin-scope.md`. Do not cache results across updates or introduce extra API calls.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
