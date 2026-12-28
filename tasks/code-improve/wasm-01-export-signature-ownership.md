# IMPROVE-WASM-01 — Avoid duplicate signatures for ordinary Wasm exports

- **ID** IMPROVE-WASM-01
- **Disposition** confirmed
- **Severity** low
- **Location** `edgion-wasm/src/lib.rs:1187-1224`

## Summary

Keep one owned signature for each function export unless a second report entry needs it.

## Details

`analyze_valid_module` constructs a `FunctionSignature`, clones it into `ExportInfo`, then checks marker and hook rules. For ordinary exports and rejected hooks the original is discarded. A matching hook needs a separate owned signature in `HookInfo`.

## Impact

Nonempty signatures duplicate parameter and result vectors and their type strings during offline inspection and Gateway module analysis. The per-module cost grows with exported signature cells, within the existing limits.

## Suggested fix

Borrow the signature for classification, move one copy into the export inventory and clone only for an accepted hook with a second owner. Every export must remain recorded even when diagnostics reject a marker or hook. Keep both function-export kinds, report ordering, ABI diagnostics and preflight charges unchanged.

## Acceptance and verification

- Run `cargo test -p edgion-wasm`. Preserve `report_json_shape_is_stable`, SDK fixtures, hook rejection, export-kind classification and repeated signature-cell budget tests.
- Compare complete serialized reports for ordinary exports with nonempty signatures, valid hooks, bad hooks and ABI markers. Verify the ordinary path has no signature clone.

## Notes

Preserve both inventory and hook ownership. This affects analysis only and makes no claim about Wasm request execution.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
