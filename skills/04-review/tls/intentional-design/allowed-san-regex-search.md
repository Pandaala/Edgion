---
name: allowed-san-regex-search
description: Use when reviewing partial or full regex matches in the downstream EdgionTls client SAN allowlist.
knowledge_type: intentional-design
---

# Allowed SAN regex search boundaries

## Conclusion and scope

For `EdgionTls.spec.clientAuth.allowedSans`, operators choose the match
boundaries. `RegularExpression` searches one typed leaf SAN value at a time.
Use the default `Exact` for a fixed URI, or anchor a regex with `\A(?:...)\z`
to constrain the whole value. See the [operator guide](../../../../docs/en/ops-guide/gateway/tls/edgion-tls.md).

## Rationale and evidence

Search semantics date to `8a62b1af4`. Both `allowed_san_config_error` and
`AllowedSan::compile` pass the trimmed pattern to `compile_bounded_regex` in
`edgion-resources/src/resources/allowed_san.rs`. Gateway `TlsStore` rebuilds the
[prepared matcher](../regression-guards/allowed-san-publication-prepared-matcher.md)
after sync. The BoringSSL leaf callback calls `validate_san_whitelist`.
In `edgion-common/src/allowed_san.rs`, `cert_san_matches_entry` checks type and
any required OtherName OID before `match_presented_value` calls `Regex::is_match`.
The [case mode](../regression-guards/allowed-san-regex-case-mode.md) is independent.

## Alternatives and limits

The product decision retains deliberate prefix, suffix and substring rules.
Implicit full matching would silently reject clients selected by rules such
as `/ns/prod/` or `/sa/api$`. The accepted risk is that a trusted client with
an unintended identity can satisfy the SAN check. For example, `/sa/api`
admits `/sa/api-debug`, and `/sa/api$` still spans namespaces. Certificate
chain checks and any configured CN constraint still apply. This decision
does not define regex behavior for other fields.

## Verification and re-evaluation

`cargo test -p edgion-common --lib allowed_san::tests` passed all 19 tests,
including `regex_search_respects_operator_supplied_identity_boundaries` for
unanchored, suffix, prefix and full URI matches through the prepared matcher.
This verifies the matching decision in isolation from a live TLS handshake.
Revisit if the regex engine, SAN projection or operator contract changes,
or if a new policy requires full identity matches.

## Resolution references

- `res4-05` — the user accepted the documented search behavior and its
  authorization risk. Runtime matching is unchanged.
