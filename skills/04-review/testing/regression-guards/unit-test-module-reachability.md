---
name: unit-test-module-reachability
description: Use when reviewing duplicate Rust test modules after a unit-test layout change.
knowledge_type: regression-guards
---

# Verify unit-test reachability from the crate root

## Conclusion and scope

Follow the active module declarations from the crate root before editing or
removing a duplicate test suite. The [layout checker](../../../../cicd/checks/check_unit_test_layout.py)
scans every Rust source file, so a declaration in an unreachable file can
satisfy its inventory. The [unit-test layout rules](../../../05-testing/00-unit-testing.md)
require preserving test identities and coverage.

## Rationale and evidence

In the Gateway, `routes::http` [selects the test file explicitly](../../../../edgion-gateway/src/routes/http/mod.rs)
with `#[path]`. The selected [mod_test.rs](../../../../edgion-gateway/tests/unit/routes/http/mod_test.rs)
defines `route_matching_tests` inline. The sibling `src/routes/http/tests.rs`
was unreachable and referenced a second copy under `tests_test/`. Changes
to that copy could never fail the suite. Both unused files were removed.

## Alternatives and limits

Test names alone cannot identify which copy runs. Check the module chain
and compare assertions and helpers before deletion. All 38 cases in the
unused copy retained their assertions in the live suite, which also covers
hostless matching more extensively and has two additional cases.

## Verification and re-evaluation

Before and after removal, `cargo test -p edgion-gateway --lib -- --list`
produced identical output (7,242 tests). All 40 tests selected by
`cargo test -p edgion-gateway --lib routes::http::tests::route_matching_tests`
passed. Recheck reachability when changing module paths, target declarations
or feature gates. These counts describe the default-feature run only.

## Resolution references

- IMPROVE-GATEWAY-01 (confirmed, fixed) — unreachable HTTP route matching suite.
