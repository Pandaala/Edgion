# IMPROVE-GATEWAY-01 — Retire the unmounted HTTP route matching suite

- **ID** IMPROVE-GATEWAY-01
- **Disposition** confirmed
- **Severity** low
- **Location** `edgion-gateway/src/routes/http/mod.rs:16-18`, `edgion-gateway/src/routes/http/tests.rs:1-3`, `edgion-gateway/tests/unit/routes/http/tests_test/route_matching_tests.rs:1-1865`

## Summary

Remove the disconnected test module and its obsolete copy of the HTTP route suite. Keep the live module and its test identities intact.

## Details

`#[path]` resolves `mod tests` to `tests/unit/routes/http/mod_test.rs`, which defines `route_matching_tests` inline. Only the unreachable `src/routes/http/tests.rs` points to the other file. `cicd/checks/check_unit_test_layout.py:433` scans every source file for mounts, so this declaration can satisfy the layout inventory without Cargo ever compiling the copy.

## Impact

The two unmounted files occupy 1,868 lines. Editing them can leave the executed tests unchanged. The live suite already has newer gateway publication fixtures, hostless assertions and two additional cases. There is no expected test-time saving.

## Suggested fix

Delete only the unreachable three-line source module and the suite it names. Leave `mod.rs` and `mod_test.rs` in place. Do not register the stale copy as a second suite or change test visibility.

## Acceptance and verification

- Compare the 38 stale test names and their assertions against their same-name live counterparts. Preserve any unique assertion discovered on the implementation revision.
- Compare `cargo test -p edgion-gateway --lib -- --list` before and after. The full identity set must be unchanged, including the 40 live route matching tests at this revision.
- Run `cargo test -p edgion-gateway --lib routes::http::tests::route_matching_tests` and `python3 cicd/checks/check_unit_test_layout.py`.

## Notes

Follow `skills/05-testing/00-unit-testing.md`. The historical route fixture reference in `skills/04-review/routing/regression-guards/http-route-manager-legacy-alias-removed.md` predates this module layout.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
