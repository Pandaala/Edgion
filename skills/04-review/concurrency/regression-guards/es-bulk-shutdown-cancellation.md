---
name: es-bulk-shutdown-cancellation
description: Read when reviewing LinkSys Elasticsearch bulk-ingest shutdown findings about the retry loop having no shutdown-aware cancellation / tokio::time::timeout not aborting the JoinHandle / old bulk task retrying detached after hot-reload.
knowledge_type: regression-guards
---

# LinkSys Elasticsearch bulk-ingest shutdown cancellation (link-sys-F016)

**Status / verdict**: fixed (link-sys-F016, 2026-05-25)

## Retry admission and drain

The original link-sys-F016 fix added cancellation and an explicit abort
backstop. The later `elasticsearch-bulk-item-retry-semantics` correction
covered shutdown during backoff. An unbiased select could still allow a
retry when the timer and shutdown were both ready on the next poll.

In Gateway Elasticsearch `bulk.rs`, `wait_for_retry` gives priority to a
true watch value or a closed channel. It checks the receiver again when
the timer wins. False updates do not restart the delay. A signal after
the final check cannot atomically revoke a network send.

This gate applies to retries. During final drain, `flush_batch` still
allows a first send for each buffered sub-batch. `EsLinkClient::shutdown`
captures the bulk task's abort handle and requests cancellation after the
10-second join timeout. Timing out a join alone would leave the task running.

## Verification and re-evaluation

`shutdown_wins_when_retry_timer_is_also_ready` holds the request unpolled
until both events are ready and checks the attempt count for explicit shutdown
and sender closure. `false_watch_update_preserves_retry_deadline` checks the
original deadline. The pre-signaled and mid-wait cases remain covered by
`test_send_bulk_request_aborts_retry_on_shutdown` and
`test_retry_backoff_is_cancelled_after_wait_starts`. Both new tests passed
in isolation. A standalone poll-delay experiment using the extracted helper
allowed 69 of 128 retries after shutdown before the change and zero of 128
afterward. Those counts describe the forced race, not production frequency.
Recheck these cases
when changing watch semantics, retry scheduling or final draining.
