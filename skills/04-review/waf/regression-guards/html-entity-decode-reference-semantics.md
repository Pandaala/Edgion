---
name: html-entity-decode-reference-semantics
description: Use when reviewing the native WAF htmlEntityDecode transformation, its reference boundaries, optional semicolon and name case rules.
knowledge_type: regression-guards
---

# htmlEntityDecode follows the libmodsecurity reference boundaries

## Conclusion and scope

`html_entity_decode` and `decode_entity_reference` in
`edgion-waf/src/seclang/transform.rs` decode a reference that starts at `&`:

- `&#` followed by the maximal run of ASCII decimal digits, or `&#x`/`&#X`
  followed by the maximal run of ASCII hex digits, is a numeric reference.
- Otherwise the maximal run of ASCII alphanumerics is a name. It decodes only
  when the whole run equals a table name ignoring ASCII case: `quot amp lt gt
  nbsp` (the libmodsecurity set) plus Edgion's `apos colon newline sol tab`.
  `&LT;`, `&Lt` and `&AMP;x` decode; `&ampx` and `&ltest;` do not.
- The terminating `;` is optional for both kinds and is consumed when it
  directly follows the run: `javascript&#58alert(1)` becomes
  `javascript:alert(1)`, `&#x3c` becomes `<`, `&#58;;` becomes `:;`.
- A reference with an empty run (`&`, `&;`, `&#`, `&#x`, `&#xZZ`) or an unknown
  name emits `&` and scanning resumes at the next byte, so the rest is copied.
- The value is emitted as UTF-8. A value that is not a Unicode scalar value,
  including a `u32` overflow, becomes U+FFFD.

The borrowed identity gate is unchanged: an input without `&` is a no-op.

## Rationale and evidence

CRS rules (941xxx XSS, 920/921/944) apply `t:htmlEntityDecode` and their
regression fixtures are validated against ModSecurity and Coraza. ModSecurity
v3.0.14 consumes the longest digit run for `&#`/`&#x` or alphanumeric run for
a name, then consumes an optional `;`. For names, that version compares a
fixed-length prefix, while Edgion compares the entire run. Browsers likewise
decode `&#58`, `&#x3c`, `&lt` and `&LT`
without `;`. Requiring `;` and exact-case names let
`<a href="javascript&#58alert(1)">` keep its literal form and miss 941170
(finding `waf-03`, re-confirmed by review finding F-S2-1).

## Alternatives and limits

Edgion intentionally preserves the Unicode scalar value of a numeric reference
when encoding the bytes inspected by the rule. ModSecurity v3.0.14 writes the
low byte of the `strtol` result for both decimal and hexadecimal references.
The outputs already differ at 0x80. For example, `&#233;` produces UTF-8
`C3 A9` in Edgion and the single byte `E9` in ModSecurity. For `&#x141;`,
truncation would make a rule see ASCII `A` in place of U+0141. The accepted
cost is that a byte-oriented rule can match differently across the two engines.
See the [ModSecurity numeric decoder](https://github.com/owasp-modsecurity/ModSecurity/blob/v3.0.14/src/actions/transformations/html_entity_decode.cc#L51-L100).

Edgion recognizes the five reference names plus the five additional names
listed above. Its table covers a subset of HTML5 named references.

## Verification and re-evaluation

`cargo test -p edgion-waf --lib html_entity` runs
`html_entity_references_follow_reference_semicolon_and_case_rules` (failed on
`javascript&#58alert(1)` before the 2026-11-07 fix) and
`html_entity_delimiters_preserve_decoding_and_output_limits` (its `&amp` row now
expects `&`). The CRS 4.25.1 FTW offline inventory after the change reported
`active_rules=567 admitted=4741 passed=4741 mismatched=0 negative_admitted=896
negative_mismatched=0`, identical to the baseline. The focused
`html_entity_references_follow_reference_semicolon_and_case_rules` test passed
during the waf5-06 review, including the UTF-8 and replacement-character cases.
Revisit the encoding decision if a supported ruleset demonstrably relies on
single-byte output or Edgion adopts byte-for-byte compatibility as a requirement.
Recheck the reference comparison when the named table or reference version changes.

## Resolution references

- `waf-03` (fixed 2026-11-07): `htmlEntityDecode` required `;` and exact-case
  names; F-S2-1 in the 2026-11-07 transforms review confirmed it.
- F-S2-6 / `waf5-06`: the maintainer accepted the numeric output difference
  and retained UTF-8.
