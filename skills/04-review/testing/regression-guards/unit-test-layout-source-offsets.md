---
name: unit-test-layout-source-offsets
description: Use when reviewing Rust literal scanning and source offsets in the unit-test layout checker.
knowledge_type: regression-guards
---

# Unit-test layout scanning preserves source offsets

## Conclusion and scope

The [layout checker](../../../../cicd/checks/check_unit_test_layout.py) masks
comments and literals in production sources and top-level integration test
owners. Keep character offsets and newlines aligned with the original text.
`check()` uses those offsets to read attributes, distinguish real support
mounts from quoted examples and report source lines under the
[test layout rules](../../../05-testing/00-unit-testing.md).

## Rationale and evidence

On ordinary code, both literal probes in `mask_non_code` used to match against
`text[i:]` before advancing one character. Copying both suffixes at every
position made cumulative copying quadratic. The compiled patterns now match
at `i` in the original text. Their `end()` offsets already identify the next
character after a character literal or the start of a string body. Adding
`i` again would skip code or miss the closing delimiter.

## Alternatives and limits

This change removes those suffix copies. It makes no claim about quadratic
peak memory or the complexity of other patterns. The checker retains its
existing literal grammar and does not resolve Rust module reachability.

## Verification and re-evaluation

All 12 [focused tests](../../../../cicd/checks/test_check_unit_test_layout.py)
passed. The suffix-slice test failed on the old scanner. Masks matched
byte-for-byte against revision `7a5eeea8f` for 1,355 source files and 55
integration owners. On Python 3.9.6 the full guard passed with 1,185 mounts
across 10 crates in both runs (32.38 s before, 5.20 s after). These local
timings are observations only. Recheck offset parity and scanning cost when
changing literal patterns, cursor advancement or mask consumers.

## Resolution references

- IMPROVE-CI-01 (confirmed, fixed) — repeated source suffix copies in literal probes.
