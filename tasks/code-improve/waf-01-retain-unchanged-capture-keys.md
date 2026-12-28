# IMPROVE-WAF-01 — Keep unchanged capture keys across single-member rule commits

- **ID** IMPROVE-WAF-01
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-waf/src/seclang/transaction/units.rs:47-100`, `edgion-waf/src/seclang/transaction/predicate.rs:682-720`

## Summary

Avoid copying the previous capture-key set when a matched single-member unit produces no replacement captures.

## Details

After a prior capturing rule, `stage_single_member_unit` clones the key vector and each owned key before processing matches. `apply_member_match` updates match observers but returns before touching keys when its capture list is empty. A successful ordinary commit then replaces the original vector with its equivalent copy.

## Impact

A sequence of matching noncapturing rules can repeatedly allocate and copy the same retained keys. Empty prior sets have no allocation to save. JSON handles are cheaper than owned keys.

## Suggested fix

Keep the original key set intact until successful admission. Prepare a replacement lazily on the first actual capture or use an equivalent no-change representation. Account for every match in the unit, including a later match with captures. Preserve observer resets, staged writes, action order, rollback, retained-byte limits and chain branch accounting. Do not redesign chain execution.

## Acceptance and verification

- Add capture, noncapture and recapture sequences, multiple matches with a late capture, and rollback after action or admission failure. Compare full state and work counters against the frozen staging oracle.
- Run `cargo test -p edgion-waf` and compare allocation counts on a capture-heavy `transaction_crs` workload. Check retained spare capacity and the empty-prior-key case. Keep the change only if the targeted copies disappear without a material regression.

## Notes

See `skills/04-review/waf/regression-guards/tx-unit-staging-in-place.md`. The documented remaining copy has a narrower trigger than general transaction staging.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
