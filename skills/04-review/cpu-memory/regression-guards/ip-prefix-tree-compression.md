---
name: ip-prefix-tree-compression
description: Check direct IP prefix compression, skipped-bit verification and memory tradeoffs in the shared radix matcher.
knowledge_type: regression-guards
---

# IP prefix trees preserve terminals under path and level compression

## Conclusion and scope

The shared IPv4 and IPv6 matcher builds Patricia trees directly. For R distinct
rules in one nonempty address family, the builder has at most 2R - 1 nodes.
The unified matcher freezes to LC-trie by default. Its frozen vector uses
at most 2R - 1 slots including holes. Explicit Patricia freeze keeps the
same bound. A rule can terminate at a node with one child.
Eliminating such a terminal changes group attribution and fallback.

## Rationale and evidence

Gateway `EdgionConfigDataStore::compile_ip_list` passes enabled IpList groups
to `build_grouped_matcher_partial`. The previous `BinaryRadixBuilder` allocated
one boxed node per unshared prefix bit and copied every node at freeze time.
Sparse IPv6 host entries made both phases expensive. Compressing only the
frozen vector would retain that construction peak.

In `edgion-algo/src/matcher/radix_ip/binary.rs`, insertion splits at the first
difference or a shorter terminal. Both `lc_trie.rs` and `binary.rs` verify the full prefix before
accepting a label, even at the root. A mismatch preserves the last covering
terminal. Boolean membership can stop earlier than group lookup. The existing
[ACL evaluation contract](../../ip-restriction/regression-guards/deny-allow-default-algorithm-extracted-to-evaluate-ip-access.md)
and [central publication](../../plugin-runtime/regression-guards/edgion-config-data-incremental-atomic-publication.md)
continue to apply.

## Verification and re-evaluation

`cargo test -p edgion-algo` passed with 178 unit tests and 9 doc tests.
The binary matcher tests cover both insertion orders, all prefix lengths,
skipped-bit misses, duplicate conflicts, the sparse node bound and both
lookup modes against a linear oracle. The optimized `radix_ip` benchmark
checked hits and misses for nine distributions. See the [algorithm record](../../../12-algorithms/ip-radix-matching.md)
for the measurements and their limits. Larger IPv6 nodes cost more on dense
lists and small sparse misses can slow down. Re-evaluate those cases before
changing node layout or stride selection. No CIDR count cap or
change in acceptance policy was introduced.

## Resolution references

- `common-06` (P3) corrected the per-bit expansion in both phases. The original
  amplification estimate depends on the prefix distribution.
