---
name: json-body-scan-single-blocking-job
description: Use when reviewing DSL json_get on strings or bodies, json_select, ReadBodyScanner, or BodyStorageView::scan_read.
knowledge_type: regression-guards
---

# DSL string and Body JSON scans use one blocking job per parse

## Conclusion and scope

`json_get(Body)` and `body.json_select` parse the request body through the
request-body-owned pull interface `ReadBodyScanner`. `DslBodyOps::scan_read_with`
reserves the shared `BodyScanBudget`, then `RequestBodyState::scan_read` →
`BodyStorageView::scan_read` runs the
serde parser in exactly one Tokio blocking job. It reads the immutable `BodySnapshot`
through `SnapshotRead`, an `io::Read` over the same `SnapshotChunks` cursor used
by push scans: memory segments are borrowed, disk segments are read into one
reusable budgeted scratch buffer, and both are fetched in 64 KiB chunks.

Do not reintroduce a per-scan OS thread, a channel between storage and the
parser, a per-chunk owned copy, a scan semaphore, or an
async-reader `block_on` bridge. JSON policy (path selection, capture limits,
decoded-key uniqueness, `Missing`/`TooLong`/`KeyLimit`) stays in
`plugins/http/dsl/lang/body_scanners.rs`; snapshot traversal stays in
`request_body/storage.rs`.

For `dsl-json-scan-concurrency`, `JsonPathScanner::scan_owned` passes the
existing `Arc<str>` and path directly to `run_blocking_scan`. The parser borrows
the input bytes inside one blocking job. Both string and Body jobs use
[direct Tokio submission](../../http-body/regression-guards/request-body-storage-io-deadline.md).
Dropping the waiter releases unclaimed input and requests cancellation of
the queued task. Once started, a string
parse may finish after cancellation and Body scans check between chunks.
Decoded keys and parser scratch live within the parse. Selected output can
outlive the job in the task result or VM. See
[plugin memory ownership](../../plugin-runtime/regression-guards/plugin-working-memory.md).

## Decoded key uniqueness

For `gw-ext3-02`, repeated assignments, subtree resets and accumulator
replacement previously let the last decoded member win. This differed from
[strict JSON reconstruction](bounded-json-reconstruction.md) and could expose
ambiguous values to routing or authorization scripts. Every map now uses
`ObjectKeys` before reading a value. `ValidateOnly` visits unselected branches
and overflow tails where `IgnoredAny` would bypass nested objects. Duplicate
names, including escape aliases, invalidate all captures. The VM returns
`nil` or a map of all `nil` values. Scripts still decide how to handle absence.
Repeated selector paths under distinct names remain valid.

Follow the [JSONPath memory contract](../../../01-architecture/02-gateway/dsl-engine-security-model.md)
for the shared live key charge. `ObjectKeys` stores the first key separately
and allocates a hash table only for additional keys. At the budget boundary,
an already seen name still invalidates the document. A new key exceeding the
budget raises `JsonLimitExceeded` for strings. For Body scans the VM maps
`KeyLimit` to `BodyAccess` so `Ignore` cannot skip a script's rejection check
and continue processing. Both Body readers return the fixed HTTP 500.
Full traversal also applies serde JSON token and nesting checks to skipped
values and may require scratch for an unselected string. The live key
budget does not cover this scratch space.
Do not substitute the raw parser's whole-input cap or retain a full Body DOM.

## Rationale and evidence

Historically, each Body JSON scan acquired a JSON permit, spawned a new
`edgion-json-path`/`edgion-json-select` OS thread fed by `mpsc::sync_channel(2)`,
then acquired a second permit for a `spawn_blocking` push scan that copied every
chunk into a `Vec`. The thread existed only to adapt serde's pull `Read` to the
push-based `RawBodyScanner`. Parse termination was observed only on the next
failed `send`, so the number of charged chunks after a malformed document was
racy.

Current semantics preserved by the cursor/reader:

- Cancellation and scan-budget checks happen before every chunk fetch; a chunk
  is charged when fetched, including the chunk whose consumption reveals parse
  termination. A parser that stops early is charged only for fetched chunks.
- A chunk error (budget exhaustion, cancellation, storage failure) is retained
  by `SnapshotRead` and returned after `scan`, overriding the parser's
  `Missing`, so `ScanLimitExceeded` and storage-failure policy are unchanged.
  Errors leave the DSL reservation unsettled (no refund).
- `deserializer.end()` still reads to EOF, so full-document validation and the
  trailing-data `Missing` result are unchanged.
- A known-empty body runs the scanner on `io::empty()` through the blocking
  pool (parity with `scan_raw`) with zero bytes charged. A not-buffered
  body still reports `NotBuffered`.

## Alternatives and limits

- Keeping the thread and pooling it was rejected: it keeps two blocking contexts
  and the chunk copy.
- `block_on` over the async `RequestBodySnapshotReader` was rejected by the task
  scope because it would nest runtime blocking inside the scan job.
- serde_json's `IoRead` pulls one byte per `read` call, so `SnapshotRead::read`
  delegates to the `&[u8]` reader (keeping std's single-byte fast path); budget
  and cancellation checks run only per chunk fetch.

## Verification and re-evaluation

`owned_json_burst_and_spilled_scan_keep_independent_results` checks concurrent
string and spilled Body results, escaped duplicate names and overflow.
The [storage tests](../../http-body/regression-guards/request-body-storage-io-deadline.md)
cover queued and running cancellation. Revisit scheduling if mixed traffic
shows unacceptable Body wait times.

For `gw-ext3-02`, `cargo test -p edgion-gateway --lib -- plugins::http::dsl`
passed 543 tests in the initial run, including escaped aliases, skipped
subtrees, overflow tails, live key accounting and one-pass memory/spill
VM results. After tightening Body key-limit handling, the expanded run with
filters `plugins::http::dsl request_body::` passed 666 tests. These include
the final HTTP 500 under `Ignore` for both Body readers, full-budget duplicate
precedence, and unselected number and nesting limits. These tests do not
measure allocation or throughput.

Verified on 2026-11-05 with `cargo test -p edgion-gateway --lib -- request_body::
plugins::http::dsl` (all passed), including:
`scan_read_streams_memory_disk_and_mixed_snapshots_off_the_caller`,
`scan_read_charges_only_fetched_chunks_when_the_parser_stops_early`,
`scan_read_budget_exhaustion_overrides_the_parser_result`,
`cancelled_scan_read_fails_the_next_chunk_fetch` (deterministic: the scanner
waits until its future is dropped, then the next fetch must fail),
`body_facade_failed_pull_scan_keeps_the_scan_reservation`,
`known_empty_pull_scanner_reads_an_empty_body_without_charge`,
`truncated_and_malformed_json_bodies_return_missing`,
`json_path_scan_over_spilled_storage_keeps_budget_and_validation_policy`, and the existing spilled
VM tests in `dsl/mod_test/body_value.rs`. No micro-benchmark was recorded; the
thread elimination is structural. That run did not inject a disk read
failure into a pull scan. The [scan deadline tests](../../http-body/regression-guards/request-body-storage-io-deadline.md)
now simulate a stalled read in the shared cursor. This covers timeout
handling separately from ordinary file I/O errors.

Re-evaluate on changes to serde, key accounting, subtree skipping or capture
failure precedence. Re-evaluate if scheduling changes, if another Body parser needs
`io::Read`, or if Body JSON parsing moves off the blocking pool.

## Resolution references

- `gw-ext3-02` (P3), corrected the last-wins behavior of both JSONPath readers.

- `dsl-07-json-scan-transport-ownership` (P2 task; the untracked task file was
  removed on completion), fixed 2026-11-05.
