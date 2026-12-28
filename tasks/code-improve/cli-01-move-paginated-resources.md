# IMPROVE-CLI-01 — Move page items into the CLI aggregate output

- **ID** IMPROVE-CLI-01
- **Disposition** confirmed
- **Severity** low
- **Location** `edgion-cli/src/cli/commands/get.rs:199-267`, `edgion-cli/src/cli/output.rs:175-195`

## Summary

Stop deep-cloning every selected item during `get --all` JSON and YAML output.

## Details

`list_all_paginated` owns a parsed page, applies namespace filtering, then extends `accumulated_items` with `items.iter().cloned()`. Only the sibling `continue_token` is needed before the page is discarded. The final printer already accepts an owned vector.

## Impact

Every selected nested resource is copied recursively during accumulation. A page temporarily retains both its source trees and their copies. The full aggregate is still required for the existing output format.

## Suggested fix

After filtering, access the mutable array with `get_mut` and `as_array_mut`, then append its items to the accumulator by move. Preserve cursor extraction from the page, missing or non-array behavior, item order, output shape and table/wide streaming.

## Acceptance and verification

- Run `cargo test -p edgion-cli --lib` and the CLI pagination tests. Add a multi-page JSON and YAML case with nested data and an empty filtered middle page that has a continuation token.
- Compare displayed item order and terminal error behavior. Verify Table and Wide still stream each page. Confirm the aggregation loop no longer clones each item.

## Notes

The existing namespace-selection tests in `edgion-cli/tests/unit/cli/commands/get_test.rs:142-193` establish the cursor boundary. This task does not change single-resource output or the request API.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
