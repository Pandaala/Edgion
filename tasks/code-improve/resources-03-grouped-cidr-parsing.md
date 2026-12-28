# IMPROVE-RESOURCES-03 — Parse grouped IP entries once before matcher insertion

- **ID** IMPROVE-RESOURCES-03
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-resources/src/matcher/ip_cidr_helpers.rs:14-47,117-211`

## Summary

Reduce parsing and allocation in the shared grouped-IP validation pass used by the Controller and Gateway.

## Details

`visit_valid_entries` validates a CIDR and then obtains its normalized spelling for duplicate detection. The validator collects slash-separated parts and parses the IP twice. Conversion copies already-suffixed text and re-parses bare addresses. Controller diagnostics and Gateway partial compilation both traverse this path.

## Impact

The extra parsing, temporary split vectors and owned textual keys scale with the number of IP entries on each configuration rebuild. The radix matcher still needs its own insertion semantics.

## Suggested fix

Use one validated parse in the shared visitor. Split at the first slash and explicitly reject additional separators with the same error priority. Borrow the original CIDR spelling for deduplication and own only bare-IP expansions. Keep public helper behavior, including `to_cidr_format` passing slash-bearing input through. Leave radix insertion and strict compilation separate.

## Acceptance and verification

- Run `cargo test -p edgion-resources --lib ip_cidr_helpers` plus the Controller and Gateway EdgionConfigData suites. Compare errors, groups and winners for IPv4, IPv6, multiple slashes, invalid prefix values and empty groups.
- Cover bare versus explicit host prefixes, host bits, mapped aliases, first-entry wins, label exhaustion and all-invalid empty matchers. Preserve strict conflict behavior and the exact partial error order.

## Notes

See `skills/04-review/ip-restriction/regression-guards/deny-allow-default-algorithm-extracted-to-evaluate-ip-access.md`. Textual duplicate detection and radix equivalence are separate contracts.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
