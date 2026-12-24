---
name: ip-radix-matching
description: Shared IPv4/IPv6 Patricia tree construction, frozen layout, and longest-prefix lookup contract.
status: shipped
---

# Patricia radix matching — IP/CIDR policy

## What we run today

`edgion-algo/src/matcher/radix_ip/` owns the canonical IP/CIDR matcher used by
Controller, Resources, and Gateway policy consumers. `IpRadixMatcher` interns group
labels and keeps separate optional IPv4 and IPv6 trees. Native IPv4 and IPv4-mapped
IPv6 inputs query only the IPv4 tree; other IPv6 inputs query only the IPv6 tree.
The unified builder applies the same policy to mapped-only CIDRs (ARCH-181):
a normalized mapped IPv6 prefix of length 96 through 128 is inserted into the
IPv4 tree with 96 subtracted from its prefix length. Native and mapped aliases
therefore share terminal ownership and longest-prefix selection. Broader IPv6
prefixes, IPv4-compatible addresses and native IPv6 rules remain in the IPv6 tree.
Raw `IpCidr` parsing and the low-level IPv6 builder retain IPv6 bit-prefix semantics.

Both families use the same private Patricia tree, specialized for `u32` and
`u128` through `BitKey`. The builder inserts directly into the compressed tree.
It compares the new key with the current node's representative key using XOR and
leading zeros, capped at the incoming prefix length. If the keys diverge inside
the edge, insertion creates a fork at the shared length. A shorter covering rule
becomes the parent, and a rule ending at an existing fork labels that fork.
Only the high `prefix_len` bits of a representative key are significant.

## Lookup and storage contract

The root can have a nonzero prefix length. At each visited node, check that the
query agrees on the entire prefix **before** using the label or following a
branch. A mismatch returns the last covering terminal, or no match if none
exists. Boolean `contains` stops at the first terminal. Both group APIs and
public frozen tree lookups prefer the longest matching prefix. A full-width
terminal ends traversal before any attempt to read bit 32 or 128.

Each descent increases prefix length strictly. For address width W, insertion
and lookup visit at most W + 1 nodes. For R distinct rules in a nonempty
family tree, there are R terminals and at most R - 1 unlabeled forks, each with
two children. This bound applies during construction and after freeze. A
terminal may have zero, one or two children. Same-label duplicate prefixes
are idempotent and conflicting labels produce `DuplicateCidr`. Empty builders
and counts exceeding `u32::MAX` fail before allocating the frozen array.

Freeze counts nodes and emits them into one contiguous vector in DFS pre-order.
Each pass takes O(R) time with recursion bounded by W + 1. Index zero identifies
the root and serves as the absent-child sentinel, since all real children have
positive indices. Each node stores the key, two `u32` child indices, a `u16`
label ID (zero for an unlabeled fork) and a `u8` prefix length. On the measured
arm64 target the frozen nodes occupy 16 bytes for IPv4 and 32 bytes for IPv6.
Lookup uses no allocation, string conversion, lock or dynamic dispatch.
Readers share immutable snapshots.

## Selection evidence

The previous one-node-per-bit builder and frozen vector kept long unary paths.
For sparse IPv6 host lists, most of those nodes held no label or alternative
branch. Direct compression removes those paths in both phases. A freeze-only
conversion would still pay the boxed construction cost.

Run `cargo bench -p edgion-algo --bench radix_ip`. Compare the same benchmark
source against the pre-change library (commit `38c8f1845`) and the compressed
library. The following local comparison used Apple M4, macOS arm64, rustc 1.99.1,
release libraries and the same driver compiled with `rustc -O`. Times are
medians over three alternating old/new runs. Build includes parsing, insertion
and freeze. Lookup shows `matched_group` batch means in ns/query at P50 and
P99 (200 batches of 256 pre-generated queries per case). The benchmark also
covers `contains` and 100, 1,000 and 10,000 entries.

| 50,000 rules | Build ms old / new | Hit P50 / P99 old (ns) | Hit P50 / P99 new (ns) | Miss P50 / P99 old (ns) | Miss P50 / P99 new (ns) |
|---|---:|---:|---:|---:|---:|
| Sparse IPv4 hosts | 120.09 / 15.29 | 308 / 797 | 44 / 210 | 136 / 349 | 42 / 217 |
| Sparse IPv6 hosts | 439.98 / 25.06 | 839 / 1622 | 82 / 280 | 97 / 409 | 86 / 324 |
| IPv6 hosts sharing a /64 | 233.95 / 22.19 | 819 / 1413 | 102 / 326 | 296 / 840 | 80 / 379 |
| Consecutive IPv6 hosts | 15.67 / 15.82 | 307 / 666 | 165 / 472 | 169 / 326 | 3 / 4 |
| Dual-stack subnet/host pairs | 60.09 / 10.53 | 405 / 792 | 61 / 333 | 245 / 432 | 46 / 56 |

A separate local allocation probe reused the benchmark fixtures and the
`radix_hostname` bench's counting System allocator. It sampled live requested
bytes just before builder creation, reset the peak to that baseline, and
subtracted the baseline after freeze and from the maximum during construction.
These figures include the matcher and label allocations, exclude fixture storage
and any previous generation, and do not measure RSS. The probe observed zero
allocation calls during hit/miss checks for both APIs.

| 50,000 rules | Retained MiB old / new | Build peak MiB old / new |
|---|---:|---:|
| Sparse IPv4 hosts | 13.97 / 1.53 | 34.92 / 3.81 |
| Sparse IPv6 hosts | 87.19 / 3.05 | 217.98 / 7.63 |
| IPv6 hosts sharing a /64 | 38.09 / 3.05 | 95.23 / 7.63 |
| Consecutive IPv6 hosts | 1.53 / 3.05 | 3.82 / 7.63 |
| Dual-stack subnet/host pairs | 14.88 / 1.72 | 34.05 / 3.43 |

## Tradeoffs and replacement criteria

The wider IPv6 node costs space on dense host lists with very few removable
nodes. Small sparse misses can also slow down because the old tree could stop
after a few bit tests. For 100 sparse IPv6 hosts the group miss P50 rose from
7.49 to 18.88 ns/query. These synthetic warmed batches are sensitive to host
load and address distribution. They establish no per-request latency guarantee.
The node bound scales with distinct rules and imposes no IpList admission cap.

An LC-trie could combine several branch levels during freeze. Compare that
candidate, Tree Bitmap or Poptrie against the same workloads and a representative
deployment before adding their construction and indexing complexity. A linear
scan would make lookup scale with rule count. Any replacement should demonstrate
a measurable optimized lookup or retained-memory benefit and report machine,
profile, rule distributions, build cost, percentiles and retained bytes.
Preserve the family, label, duplicate, bounded traversal, immutable snapshot
and allocation-free contracts above. Unit tests compare both lookup modes to an
independent prefix scan and check structure, split order and mapped aliases.

## References

- `edgion-algo/src/matcher/radix_ip/`
- `edgion-resources/src/matcher/ip_cidr_helpers.rs`
- [Cross-cutting unification points](../01-architecture/00-common/05-unification-points.md)
