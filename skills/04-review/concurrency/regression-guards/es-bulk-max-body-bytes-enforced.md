---
name: es-bulk-max-body-bytes-enforced
description: Use when reviewing Elasticsearch Bulk NDJSON preparation, byte limits, sub-batch ownership or retry sizing.
knowledge_type: regression-guards
---

# Elasticsearch Bulk request size and preparation

## Conclusion and scope

Gateway LinkSys `flush_batch` in `edgion-gateway/src/link_sys/providers/elasticsearch/bulk.rs`
resolves the index once and serializes one [escaped index action](../../security/regression-guards/es-ndjson-index-header-serde-json.md)
for the flush. Each document costs the action's UTF-8 byte length, its own byte
length and two line feeds. `partition_into_sub_batches` keeps equality with
`EsBulkConfig.max_body_bytes`, drops individually oversized documents with one
aggregate warning, and preserves the order of the rest.

## Rationale and evidence

The original sender did not enforce the configured limit (link-sys-F002).
After partitioning was added, the sender still discarded the action used for
sizing and the accumulated lengths. It copied each reference array, serialized
the action again on every attempt and reserved 256 bytes per document.

`SubBatch` now moves `docs` and `wire_bytes` together into the sender.
`encode_ndjson_body` reserves that length for an independently owned request body
on each attempt. Transport and 5xx retries keep the current set. For
[correlated item-level 429s](es-bulk-item-level-429-retry.md), the classifier
returns strictly increasing indices into the current attempt. In-place
compaction writes at or before each source position, then truncates the
reference array. Only retained entries contribute to the next byte count.

## Alternatives and limits

The limit bounds a single outgoing body. Original documents, references,
the action and transport buffers can coexist. This change does not establish
a heap bound, improve delivery guarantees or alter the shared retry budget,
ambiguous receipt handling or [shutdown drain](es-bulk-shutdown-cancellation.md).

## Verification and re-evaluation

In `edgion-gateway/tests/unit/link_sys/providers/elasticsearch/bulk_test.rs`,
`split_bulk_reuses_escaped_header_and_reduces_preparation_allocations`
compares exact bytes and allocation calls with the former preparation pattern
using the same partitioner. It covers escaping, multibyte documents, four
exact-limit bodies and an oversized drop. This is a local preparation
comparison, not a throughput or network benchmark.
`bulk_repeated_429_uses_current_positions_and_exact_wire_bytes` checks two
successive subset selections. The unit-test module wraps the production
encoder with `encode_ndjson` to check each attempt against its computed byte
count even when debug assertions are disabled. The assertion belongs in
the test module under the [unit-test layout rules](../../../05-testing/00-unit-testing.md).

For IMPROVE-GATEWAY-05, `cargo test -p edgion-gateway --lib elasticsearch`
passed 73 tests. The four-body fixture recorded 19 allocation calls for
the reference pattern and 11 for prepared batches with identical bytes.
The standalone `run_es_test.sh --no-build` passed all 68 checks against the
freshly built binaries, observing 10 documents with `maxBodyBytes: 256`.

Revisit if actions vary per document, framing changes, or response
classification can return unordered, duplicate or uncorrelated positions.

## Resolution references

- link-sys-F002 — body limit enforcement fixed on 2026-05-25.
- gateway-infra-02 — JSON escaping fixed on 2026-05-24. The original Value
  serialization was subsequently replaced by borrowed typed serialization.
- IMPROVE-GATEWAY-05 — confirmed duplicate preparation, corrected in the
  background sender.
