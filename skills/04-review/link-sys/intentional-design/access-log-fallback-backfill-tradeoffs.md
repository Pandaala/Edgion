---
name: access-log-fallback-backfill-tradeoffs
description: Review first-healthy access-log routing and the boundary between Gateway delivery and external recovery.
status: accepted-tradeoff
finding_id: link-sys-access-log-backfill
closed: 2026-06-17
knowledge_type: intentional-design
---

# Access-log fallback and external recovery

## Conclusion and scope

Gateway selects the first healthy sink for each entry. A healthy sender's
failure increments the typed drop counter without trying a second sink.
When Elasticsearch is unhealthy, a configured LocalFile fallback can receive
new entries. On recovery the Gateway resumes live delivery. Historical files
remain subject to rotation and are recovered externally as described in the
[operations guide](../../../../docs/en/ops-guide/observability/access-log.md#recover-fallback-files).

## Rationale and evidence

In `observe/access_log/logger.rs`, both `send` and `send_with_meta` return after
the first healthy attempt. This keeps routing single-destination and avoids
waiting for queue capacity in the request path. Saturation can still drop
live entries. Monitor `edgion_access_log_dropped_total`. See the
[health boundaries](healthy-semantics-intentional-non-flips.md).

The original 2026-06-17 decision also accepted manual replay. That part is
superseded. The former `run_backfill` waited on the same bounded
`EsLinkClient.bulk_sender` that `EsLogSender` accesses via `try_send_bulk`.
A saturated queue could exclude live submissions while the client stayed healthy.
The former `BackfillSummary.lines_backfilled` counted admission. Renaming
a file at that point excluded it from later runs even if a bulk request
subsequently failed. The historical at-least-once claim was incorrect even
without a crash. Permanent failures and exhausted retries can lose entries,
and an ambiguous acknowledgement leaves the outcome unknown. See
[bulk retry semantics](../../concurrency/regression-guards/es-bulk-item-level-429-retry.md).

## Alternatives and limits

Removing replay avoids a second delivery pipeline in the Gateway. Operators
must provision checkpointing, retry, rejection handling and retention externally.
External traffic can still load the same cluster. The testing bulk API can still
enqueue documents and must not be used for recovery. Ordinary file rotation
and writer recovery remain independent of replay.

- **Active-file rename data-loss (was Critical):** the former replay handler renamed the LocalFile sink's *active* file; `reopen_sink_if_renamed` in `local_file/data_sender_impl.rs` reclaims the base during before-batch and idle recovery. The original presence-only check missed a healthy rename followed by recreation before the checkpoint (ARCH-026). Unix recovery now compares descriptor-derived device/inode identity with active-path metadata, flushes retained bytes to the old writer, and validates the candidate path before installing the replacement with its identity and current length. Metadata/open failures preserve the old writer and keep attachment unhealthy for later retry; internal rotation refuses an unconfirmed attachment. Non-Unix recovery remains presence-only and cannot guarantee detection of same-path replacement. A stable path converges at later checkpoints; concurrent external changes are not atomic with writer validation. The worker owns native Rust size/time rotation without an external utility dependency. This corrects the historical blanket claim of rename-plus-create coverage; it does not add backfill delivery acknowledgements or exactly-once replay.
- **`RotationConfig.max_files` serde default (was Important):** a partially-specified `rotation` block used to get bare-`usize` `0` (unlimited). Now `#[serde(default = "default_max_files")]` = 10, matching the struct `Default`.

## Verification and re-evaluation

`admin_router_excludes_access_log_backfill` checks authenticated POST in both
router modes. The EsBackfill integration scenario checks live recovery, file
preservation and external rotation across two outages. For gw-infra2-02,
the router test, 64 access-log tests, five metric catalog tests and all 24
checks in `run_es_backfill_test.sh --no-build` passed. The isolated scenario
counts new entries by event time because request paths are masked.
Revisit if introducing
in-process replay, changing sink selection, or promising confirmed delivery.
Any replay design needs queue isolation and per-item outcomes before marking
files complete.

## Resolution references

- `link-sys-access-log-backfill` (2026-06-17) accepted health-based routing.
- `gw-infra2-02` fixed by removing manual replay, its config snapshot and
  its two admission counters. Old marker files require reconciliation.
