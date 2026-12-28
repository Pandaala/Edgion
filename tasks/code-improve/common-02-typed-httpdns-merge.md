# IMPROVE-COMMON-02 — Merge validated HTTP DNS families without repeat deduplication

- **ID** IMPROVE-COMMON-02
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-common/src/dns/httpdns.rs:264-278,370-425`, `edgion-common/src/dns/mod.rs:37-55`

## Summary

Avoid scanning the accumulated answer for every already-validated address in typed HTTP DNS resolution.

## Details

`parse_complete` canonicalizes addresses and removes duplicates in each response. The typed branch rejects any address outside the requested family. The resulting A and AAAA sets are disjoint, yet the merge searches the growing vector with `contains` for every item. `policy.select` then builds another set and vector.

## Impact

Typed lookups repeat up to quadratic membership work during merge and allocate another deduplication set before returning. The combined result is capped at 256 addresses. The parser has its own separate validation cost.

## Suggested fix

Move the first validated vector and append the second in order if present. Preserve the combined cap and `require_addresses`. Skip the final `policy.select` only for typed answers proven to satisfy the family policy. Keep native, untyped, preset, timeout and fallback paths unchanged.

## Acceptance and verification

- Run `cargo test -p edgion-common --lib httpdns`. Compare single and dual-family order, repeated addresses, IPv4-mapped IPv6, wrong-family rejection and empty results.
- Cover 256 and 257 combined addresses, overflow before filtering, malformed later input, one empty family and the minimum TTL from nonempty families. Retain the single primary deadline and fallback policy.

## Notes

See `skills/04-review/backends/regression-guards/dns-answer-cache-identity-and-lifecycle.md`. Retain canonicalization and family validation before relying on disjointness.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
