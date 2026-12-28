---
name: deny-allow-default-algorithm-extracted-to-evaluate-ip-access
description: Current reference-only IpList ownership, actual-owner binding, canonical borrowed matching and preserved historical review evidence.
knowledge_type: regression-guards
---

# Canonical borrowed ACL evaluation

`evaluate_ip_access_multi` is the single deny/allow/default algorithm. It consumes
ordered borrowed matcher iterators, keeps non-empty authored allowRefs as whitelist
intent even when no source is available, and returns the existing matched group Arc.
The first matching source wins; within that source longest prefix wins. Deny precedes
allow and lazy traversal stops as soon as the decision is known.

`CompiledIpAcl` binds actual HTTP/connection/TLS/GCIR field loans to the shared
IpListReadKey/read-policy core. The ACL visits those keys lazily through
`EdgionConfigDataSnapshot::ip_list`, which checks current identity/type/enable/visibility/permission.
There is no raw String-key live projector, consumer-owned inline Option matcher,
temporary Vec/SmallVec matcher union, or legacy Resources wrapper. The unused
single-matcher `evaluate_ip_access` facade is removed after its final callers.

The evaluator does not choose client address, fetch resources, decide availability
policy, or map protocol responses. HTTP uses its existing configured response;
Stream uses `access_decision_to_stream_result`. ACL absence is optional omission:
allow intent still denies misses, and deny-only absence uses its configured default.
Required Condition/Geo dependencies and trust fallback retain their distinct roles.

Historical `plugins-stream-F012` (2026-05-27) consolidated three identical local
matcher algorithms. `ARCH-028` first removed temporary borrowed-reference unions,
then the reference-only redesign removed the three local wrapper owners entirely.
The earlier F003 tradeoff is historical; it does not justify duplicate IP ownership.

Tests must prove first-source versus narrower later source, inner longest prefix,
Arc identity, early iterator termination, deny priority, IPv4/IPv6/mapped addresses,
whitelist misses and defaults. This removes intermediate matching collections;
it makes no whole-path allocation-free or numeric performance claim.

Canonical contract: [grouped lists](../../../01-architecture/00-common/04-grouped-list-pattern.md).

## Mapped CIDR insertion and query agreement

ARCH-181 corrected accepted mapped-only CIDRs that were stored in the IPv6 tree
but never reached by mapped queries. The unified algorithm builder now compiles
`::ffff:0:0/96` subnets into IPv4 prefixes; runtime query ownership is unchanged.
Strict grouped compilation rejects native/mapped aliases assigned to different
groups. Partial compilation keeps the first terminal, preserving its existing
advisory diagnostics: `collect_entry_errors` compares textual CIDRs and does not
report these semantic aliases, just as it does not normalize host-bit aliases.

Algorithm tests cover mapped /96, /120 and /128, host bits, longest-prefix lookup,
terminal aliases and excluded IPv6 families. Grouped-helper tests cover strict and
partial compilation, while HTTP tests publish actual IpLists and use `create_bound`
and the canonical evaluator to verify deny/default-Allow and whitelist decisions
for native and mapped queries. These are local unit tests, not deployed traffic or
performance measurements. No new runtime policy, logging or allocation is added.

## IpList label capacity and partial compilation

The common-06 follow-up review (CAND-B-001) found that partial compilation ignored
`TooManyGroups` from insertion. Freeze still succeeded, leaving a truncated list
with an `AllRulesValid` status. This was independent of Patricia compression.

`visit_valid_entries` now drives both Controller diagnostics and Gateway insertion.
Count labels at the first eligible CIDR per group, including names interned before
the semantic alias check above. Share the builder's `MAX_LABELS` across families.
Keep earlier entries, report each excess group once and bound the status message
with the Controller's existing formatter. The Controller builds no tree.

The `partial_label_limit` and `ip_list_label_overflow` unit tests cover the real
label boundary, aliases, a large single group, status recovery and replacement
of a live snapshot. Recheck this agreement if interning or deduplication order
changes. These checks do not establish configuration source size limits.

## Grouped CIDR validation and textual keys

IMPROVE-RESOURCES-03 fixed repeated address parsing in the shared
`visit_valid_entries` pass. Controller status and Gateway partial compilation
each parse the address once per visited `IpGroup.cidrs` entry during validation. In
`edgion-resources/src/matcher/ip_cidr_helpers.rs`, `missing_host_prefix`
rejects extra separators before address and prefix errors without collecting
split parts. `validated_cidr` borrows the original CIDR text and allocates a key
only to append `/32` or `/128` to a bare address. The public `to_cidr_format`
still passes any slash-bearing input through without validating it.

Recheck error order and first-group attribution if key normalization or radix
insertion changes. Strict compilation and radix parsing remain separate.
`cargo test -p edgion-resources --lib ip_cidr_helpers` passed 51 tests,
including borrowed spelling, both orders of bare and explicit host duplicates,
ordered partial errors, host-bit and mapped aliases, and label exhaustion.
This verifies behavior and key ownership without measuring rebuild time.
