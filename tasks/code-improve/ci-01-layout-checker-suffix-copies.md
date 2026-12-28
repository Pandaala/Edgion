# IMPROVE-CI-01 — Avoid quadratic string copying in the unit-test layout checker

- **ID** IMPROVE-CI-01
- **Disposition** confirmed
- **Severity** medium
- **Location** `cicd/checks/check_unit_test_layout.py:367-426,433-435,551-554`

## Summary

Match Rust literal patterns at an offset in the original source instead of slicing the remaining file at every code character.

## Details

In `mask_non_code`, the character and raw-string probes each pass `text[i:]` to `re.match`. For a long run of ordinary code both probes miss and the cursor advances by one. The sum of copied suffix lengths grows quadratically even though these probes only inspect the local prefix.

## Impact

Repeated temporary strings affect local pre-commit checks and CI across production crates. The cost is particularly pronounced for large Rust files. This observation concerns cumulative copying, not quadratic peak storage.

## Suggested fix

Compile both existing patterns once and use `pattern.match(text, i)`. Treat `match.end()` as an absolute offset for both character masking and string-body start. Keep the grammar, nesting, escapes, newline positions, scope, exclusions and diagnostics unchanged.

## Acceptance and verification

- Compare old and new mask strings byte-for-byte across the current source and integration owners. Include nonzero offsets, Rust lifetimes, byte characters, escaped quotes, raw delimiters and nested comments.
- Run `python3 cicd/checks/test_check_unit_test_layout.py` and `python3 cicd/checks/check_unit_test_layout.py`. Compare timings on increasing code-only inputs and the full guard with the same Python version.

## Notes

This optimization concerns scanning cost only. Do not expand the checker into a Rust module resolver or alter the test-mount contract.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
