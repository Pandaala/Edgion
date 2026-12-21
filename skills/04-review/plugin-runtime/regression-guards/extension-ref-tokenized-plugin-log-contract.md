---
name: extension-ref-tokenized-plugin-log-contract
description: Use when reviewing PluginSession logging methods or ExtensionRef nested plugin-log ownership.
knowledge_type: regression-guards
---

# ExtensionRef dispatch, timing and tokenized plugin logs

## Conclusion and scope

`PluginSession` exposes one ExtensionRef nested-log write contract: start an
`EdgionPluginsLog` with `start_edgion_plugins_log`, then append each inner
`PluginLog` through `push_to_edgion_plugins_log` using the returned token. The
trait does not expose a second method that accepts an already assembled
`EdgionPluginsLog`.

The token stores the new entry's index in the request context's pending-log
vector, not a nesting depth. Callers use it before the outer plugin stage drains
that vector. The production adapter appends through `Vec::get_mut`; if the index
is absent, it ignores the log instead of panicking. This is a defensive fallback,
not a guarantee that a token remains valid across plugin stages.

The [plugin system](../../../01-architecture/02-gateway/05-plugin-system.md)
defines the four shared stage loops and the silent per-chunk contract.
Direct and referenced plugins use the same `PluginLogMode`. Timed entries
include condition checks and early returns. References never receive a second
duration, including when lookup fails before setting `refer_to`. WAF retains
dedicated phase accounting. ExtProc and Guardrail companions charge response
header work to the original request log via the same private token lookup as
their final summaries. Otherwise an ExtProc configured to send response
headers only would report installation time while omitting its RPC. Streaming
processor and trailer time are outside these four dispatch loops.

## Rationale and evidence

The former ExtensionRef loops pushed logs without measuring inner plugins.
The outer runner skipped entries with `refer_to`, so operators saw no
per-plugin timings inside a referenced bundle. A serialization fixture with
a manually assigned duration could not detect that failure.

`plugin_runtime/dispatch.rs` now owns each stage loop. Request execution
restores the enclosing local rate-limit frame on success and short circuit.
Response errors propagate through the reference unchanged. Only the outer
adapter stages a replacement or denial, annotating the current entry before
publication even if a previous filter was the last visible log.

`ExtensionRefFilter::prepare_execution` starts the nested resource log before
request/synchronous dispatch. The async response entry first resolves silently
for its empty-stage gate, then starts the resource log and moves that same pinned
runtime into prepared dispatch. It does not resolve the nonempty target twice.
Both paths set the outer reference before starting the resource log, then check
IP dependencies before inner execution. Empty async stages create no resource log.
The request and response stage loops append completed inner logs with
the same token, preserving the resource container even when stage execution is
nested. `PingoraSessionAdapter` maps those operations to
`EdgionHttpContext::start_pending_edgion_plugins_log` and
`pending_edgion_plugins_log_mut`.

The former `PluginSession::push_edgion_plugins_log` method had no caller. It
duplicated the active contract, forced every session implementation to provide
an unused method, and kept a matching one-shot context helper alive. D0008
removed the trait method, the production and test implementations, and the
unused context helper together.

The canonical phase ownership and body-path restrictions remain in
`skills/01-architecture/02-gateway/05-plugin-system.md`; this correction does
not introduce a new logging authority.

## Alternatives and limits

Keeping both whole-container and tokenized writes would leave two apparent
ownership models without a consumer for the whole-container form. Replacing the
tokenized API with whole-container assembly would require buffering inner logs
outside the request context and would change nested stage ownership; D0008 did
not make that broader design change.

The body callback uses `resolve_runtime_silent`. Synchronous final headers
prepare one slot per timed body occurrence in the lazy response-processing
state, including repeated references. The slot retains the filter for final
name and alias projection. Resource names are captured before the sync token
expires. Each callback adds elapsed time to the matching slot without
allocating, logging or counting the requested throttle delay. Only terminal
logging emits the aggregate, once per observed occurrence, even without EOS.
Storage scales with configured entries, independently of stream length.

## Verification and re-evaluation

The Gateway runtime tests
`route_extension_times_inner_plugins_and_propagates_one_response_override`
and `repeated_body_attachments_accumulate_once_without_chunk_allocations`
exercise the real session, nested timings, frame restoration, single
replacement, repeated attachments, sub-microsecond accumulation and silent
chunk path. The DebugAccessLog `plugin_time_cost` case checks the serialized
resource group. Recheck header and body order together if scope selection,
retry gates, or response dispatch changes. A different runtime or filter
index must never receive a sample intended for another entry. Referenced
body slots precede direct filters appended to the same route runtime.
`response_companion_charges_only_its_request_owner` covers a timed wait,
same-name entries and missing owners.

The focused Gateway run passed 1,047 tests across runtime, RequestId,
response-processing layout, request and response filters, logging, WAF,
ExtProc, semantic guardrails and delegation. The preflight rejection test
checked the generic JSON, content type and length from the shared writer.
It included `body_only_gateway_and_global_timings_follow_final_header_order`.
Body-only Gateway and global scopes reserve slots without advancing IP
preflight to the header stage. An expanded run also exposed a separate
[sparse state layout assertion](../../cpu-memory/intentional-design/http-request-context-layout-budget.md#pending-request-mirrors).

Local Gateway verification passed DebugAccessLog (7 cases), BandwidthLimit
(3 cases), DanglingExtensionRef (3 cases) and the RouteExtensionRefOutcome
dynamic scenario for HTTP and gRPC. The access log contained one body timing
per BandwidthLimit attachment across the route and backend cases. A separate
ExtProc basic request returned the processor's response header and emitted
one timed owner log with a two-phase summary.

Repository-wide source search after the correction found no
`push_edgion_plugins_log` or `push_pending_edgion_plugins_log` symbol. Rust
compile and lint gates verify that every `PluginSession` implementation follows
the remaining trait contract.

Re-evaluate if ExtensionRef nested logging stops being request-context-owned,
the token no longer identifies the pending resource log safely, or stage log
draining is redesigned. Do not reintroduce a whole-container trait method
without a concrete caller and a single documented ownership model.

## Resolution references

- `gw-plugrt-03` — corrected missing inner timings by sharing stage execution.

- D0008 / `remove-dead-plugin-session-log-hook`: dead plugin-session log hook
  removed on 2026-09-21 after the integration-test freeze was lifted.
- `correct-plugin-log-token-depth-docs`: removed stale depth and debug-panic
  claims from the `PluginSession` contract on 2026-09-21.
