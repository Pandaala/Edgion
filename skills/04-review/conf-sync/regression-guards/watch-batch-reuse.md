---
name: watch-batch-reuse
description: Review Controller Watch fan-out, cursor isolation and retained JSON ownership.
knowledge_type: regression-guards
---

# Watch batch reuse

Finding `ctrl-center-04` traced a full resource clone in each subscriber's
event-ring scan followed by JSON serialization in a separate conversion task.
Look at the scan as well as the encoder when reviewing fan-out. Sharing a JSON
allocation downstream of independent scans leaves the resource copies in place.
The [Watch batch specification](../../../01-architecture/01-controller/07-cache-server.md#watch-batch-sharing)
defines the single slot, admission budget and stream semantics.

A regression test should distinguish overlapping windows from identical ones.
Hold a fill open while another subscriber requests the same cursor, exercise a
different cursor, then mutate the ring before completing the old fill. Include
an append and a reset that reuse the subscriber cursor while the store allocates
new versions. Verify the actual event contents
and shared allocation or counted serialization through the Controller Watch path.
The pre-existing large-payload gRPC test exercises transport above cache admission.

The Controller `--lib conf_sync::` run passed 77 tests, including the
[batch ownership tests](../../../../edgion-controller/tests/unit/conf_sync/cache_server/watch_batch_test.rs)
and [subscription tests](../../../../edgion-controller/tests/unit/conf_sync/cache_server/cache_test.rs).
The [large-payload gRPC test](../../../../edgion-controller/tests/conf_sync_payload.rs)
also passed.

Re-evaluate reuse if the Controller introduces per-client projections, if the
ring starts filtering events, or if transports acquire different redaction
requirements. Production hit rates and CPU savings require workload measurements.
