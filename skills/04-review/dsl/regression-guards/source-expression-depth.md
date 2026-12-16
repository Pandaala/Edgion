---
name: source-expression-depth
description: Review DSL source parsing, expression tree height and recursive compilation.
knowledge_type: regression-guards
---

# Source expression depth bounds recursive compilation

## Conclusion and scope

Controller validation and Gateway plugin construction both reach
`DslConfig::compile_and_validate`. For `source`, the parser independently
bounds syntax nesting and expression height at 64 under the
[DSL security model](../../../01-architecture/02-gateway/dsl-engine-security-model.md).
Precompiled bytecode bypasses source parsing.

## Rationale and evidence

In `edgion-dsl/src/parser/expr.rs`, `parse_expr_bp` folds postfix and
left-associative operators in a loop. Parser call depth alone missed the
resulting left-deep trees. In `compile_dsl_source`, recursive compilation
precedes instruction validation. Dropping a boxed tree also follows its depth.
The parser now carries height alongside each expression. A leaf has height
zero. A parent adds one to the maximum child height, including the receiver,
arguments, index key, binary operands or map values as applicable. Grouping
preserves height. The parser returns an error at level 65.

## Alternatives and limits

A per-loop counter misses chains joined across parentheses. Checking only
in the compiler leaves tree destruction unprotected. The source guard makes
no guarantee about manually constructed ASTs or arbitrary thread stack sizes.

## Verification and re-evaluation

`cargo test -p edgion-dsl --lib` passed 185 tests, including
`folded_expressions_use_the_longest_path` and
`long_chains_fail_before_compilation_on_a_small_stack` (256 KiB).
Recheck every new expression constructor, any parser limit change and
changes to compiler recursion. The `DslDynamic` scenario checks rejection
of a long addition chain followed by a valid update.

## Resolution references

- `gw-ext3-01` fixed in the shared source parser.
