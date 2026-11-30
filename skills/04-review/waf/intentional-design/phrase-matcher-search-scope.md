---
name: phrase-matcher-search-scope
description: Review the scope of the WAF phrase matcher and its differential coverage.
knowledge_type: intentional-design
---

# WAF phrase matching

The native phrase matcher finds pattern IDs and byte spans in a block or across
chunks. The WAF uses those results for rule evaluation and capture. It has no
production consumer for a rewritten string, byte vector, or output stream.

For `waf3-05`, the public replacement methods were removed along with their
output limits, writer errors, and UTF-8 boundary handling. This narrows the Rust
API and removes the cost of maintaining those semantics. The in-repository
callers were replacement-specific unit tests and comparison branches in the
fuzz target and pinned upstream oracle. The old fuzz replacement comparison
also exercised full-input search. The fuzz target now directly compares ordered
pattern IDs and byte spans over the entire input for each backend and prefilter
setting, including matches beyond the generated range endpoints.

In `edgion-waf/src/matcher.rs`, block scanning calls `scan_pattern_set`,
stream scanning calls `try_stream_pattern_set_chunk`, and phrase capture calls
`find` to retrieve a span. After removal, 130 matcher and Aho-Corasick unit tests
passed (two release timing tests were ignored). The pinned 1.1.5 oracle passed
5,000 deterministic cases covering block, range, anchor, earliest and stream search.

Revisit output rewriting if a concrete product consumer defines the required
output, limits, and failure behavior.

The remaining `waf3-05` matcher evaluation ended without a backend change.
A release-build comparison on Apple M4 tried a minimum-length early return in
whole-field leftmost capture search. With the scanner user-agent, PHP function
and SSRF dictionaries, the change saved about 5–19 ns per lookup when every
field was shorter than the shortest phrase. At 10% or 50% short fields the
paired median ranged from 3.2% slower to 2.5% faster across dictionaries and
two runs. The field mixes were synthetic. Reconsider if a representative
profile attributes meaningful Gateway CPU to short-field capture searches.
Streaming searches can match across chunk boundaries.
