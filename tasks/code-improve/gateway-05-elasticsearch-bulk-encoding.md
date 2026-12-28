# IMPROVE-GATEWAY-05 — Reuse Elasticsearch Bulk preparation across sends

- **ID** IMPROVE-GATEWAY-05
- **Disposition** confirmed
- **Severity** medium
- **Location** `edgion-gateway/src/link_sys/providers/elasticsearch/bulk.rs:249-274,290-318,393-429,522-532`

## Summary

Carry prepared NDJSON metadata and sub-batch ownership from partitioning through delivery.

## Details

`flush_batch` serializes the escaped index action to measure it, then discards it. Partitioning sums wire bytes but returns only references. The sender copies each reference vector, and every attempt serializes the action again and reserves an estimated 256 bytes per document.

## Impact

Even a successful first send duplicates the sub-batch reference array and encodes the same action twice. Splits and retries multiply the encoding work. Document contents still have to be written to the outgoing body.

## Suggested fix

Keep one serde-escaped action per flush. Move each reference vector and its byte count into the sender. Reserve the known wire size, including both line feeds per document. Recalculate it for ordered, correlated 429 subsets. Keep each outgoing body independently owned and preserve the existing byte ceiling.

## Acceptance and verification

- Run `cargo test -p edgion-gateway --lib elasticsearch` and the Elasticsearch integration scenario. Compare exact NDJSON bytes, escaped index names, multibyte documents, exact-limit splits and oversized drops.
- Check every attempt against its computed size. Retain mixed 5xx/429 shared budgets, ambiguous-receipt non-replay, shutdown first-send drain, retry cancellation and retirement fencing. Compare allocation counts on a split batch before claiming speedups.

## Notes

See `skills/04-review/concurrency/regression-guards/es-bulk-max-body-bytes-enforced.md` and `skills/04-review/security/regression-guards/es-ndjson-index-header-serde-json.md`. This is a background sender change only.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
