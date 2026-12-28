---
name: wasm-export-signature-ownership
description: Review signature allocation and export inventory preservation in the static Wasm analyzer.
knowledge_type: regression-guards
---

# Export signature ownership in compatibility reports

## Conclusion and scope

The CLI inspector and Gateway pre-compilation check use `edgion_wasm::analyze`.
In [analyze_valid_module](../../../../edgion-wasm/src/lib.rs), classify each
export by borrowing its signature. Move the original into `ExportInfo.signature`
in module order, even after a marker or hook diagnostic. Only a matching hook
needs an independent copy in `HookInfo.signature`, including known hooks that
Edgion does not invoke. Non-function exports keep no signature.

## Rationale and evidence

Cloning before classification duplicated the `params` and `results` vectors and
their type strings even when the local signature was then dropped. The only
export signature clone now follows a successful `matches_profile` check, in
line with [Rust coding rule 3](../../../03-coding/02-rust-coding-rules.md#rule-3-use-clone-judiciously).

## Limits and verification

Keep `Func` and `FuncExact` on the same path. Preflight and defensive report
accounting still charge a second signature for a recognized hook name before
checking its signature. Do not infer a budget reduction from fewer copies.

`cargo test -p edgion-wasm` passed 28 tests, including
[`export_inventory_preserves_signatures_and_order_across_diagnostics`](../../../../edgion-wasm/tests/unit/lib_test.rs).
Complete JSON reports matched byte for byte before and after the change for
eight WAT cases covering ordinary exports, hooks and ABI markers, plus four
Rust and Go SDK fixtures. These comparisons check output. Verify clone placement
in source when changing the export loop, report owners or hook classification.
No request execution or timing claim follows from this check.

## Resolution references

- `IMPROVE-WASM-01` — confirmed and fixed in the static analyzer.
