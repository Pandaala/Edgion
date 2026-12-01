---
name: whitespace-transformation-byte-set
description: Use when reviewing the byte set for SecLang compressWhitespace and removeWhitespace.
knowledge_type: regression-guards
---

# Whitespace transformations preserve byte 0x85

The shared `is_latin_space` predicate in `edgion-waf/src/seclang/transform.rs` recognizes
the six ASCII whitespace bytes and `0xA0`. Both transformations previously classified
`0x85` as whitespace, even inside a UTF-8 character. For example, compressing `C3 85`
produced `C3 20` and removing whitespace produced `C3`. Both now preserve `C3 85`
and standalone `85` for the rule operator. Classification remains byte-oriented,
including for `0xA0`.

`whitespace_transforms_preserve_0x85_alone_and_in_utf8` failed on the old predicate and
passed with the correction. It checks both transformations, a standalone byte, a valid
two-byte character, and an adjacent mixed run of all seven whitespace bytes. Recheck
these boundaries when changing the shared predicate or switching to code-point classification.

Source: waf5-05 / F-S2-3 in the [transformation audit](../review-evidence/known-bypass-class-audit-2026-11.md).
