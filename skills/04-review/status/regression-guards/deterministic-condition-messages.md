---
name: deterministic-condition-messages
description: Condition messages must be deterministic for unchanged inputs so status echoes converge.
knowledge_type: regression-guards
---

# Deterministic condition messages

## Conclusion and scope

Gateway status messages sort conflict names before formatting them. The shared
ListenerPortManager sorts each listener's conflicting peers; GatewayHandler
limits each sorted list of names in the aggregate condition to four entries
and reports omitted counts. Local port, inbound PROXY and shared protocol
conflicts can coexist. Their combined message must fit the 32,768-character
Gateway API condition limit even if the same name appears in multiple lists.

Repeated listener conditions include at most four sorted peers and an omitted
count. Keep the complete shared blocker graph. At 64 listeners, repeating all
253-character peer names across several conditions can exceed a cluster's
object limit even when each message fits. The regression
`conflict_diagnostics_bound_complete_status_for_maximum_listener_names`
checks individual conditions, the serialized status patch and the Gateway
for local, shared and combined PROXY conflicts in opposite declaration orders.

## Rationale and evidence

Condition `message` is a meaningful part of the canonical semantic status diff.
Previously, fresh HashMap/HashSet iteration orders could change only the message,
causing PATCH, WATCH, and another reconciliation with unchanged input. Such a
sequence has no deterministic convergence bound even if a particular run happens
to repeat an ordering and stop. A resourceVersion guard does not stop a writer
that keeps deriving different messages from fresh versions.

The fix stabilizes producers, not the comparator: real diagnostic changes must
still be written. Conflict detection, ownership, and timestamp policy are unchanged.
See [status management](../../../01-architecture/01-controller/10-status-management.md).

## Verification and limits

### Route reference diagnostics

For `route-resolved-refs-condition-message-limit`, the [shared ResolvedRefs formatter](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/status_utils.rs)
keeps the original diagnostic order and joins every message that fits. On overflow it retains
the longest prefix of whole diagnostics that fits alongside the exact omitted count. The
[Route CRDs](../../../../config/crd/gateway-api/gateway-api-standard-v1.6.2.yaml) limit each condition message to
32,768 Unicode characters, including separators and the summary. The reason still comes from
the complete error list. A single oversized diagnostic can therefore produce only the count.

Previously a single owned HTTPRoute or GRPCRoute parent could produce 38,142 characters of
missing-Service diagnostics. A schema violation in that field prevents publication of the
entire status patch, including the current generation's parent acceptance. This boundary is
independent of the [parent list capacity decision](../intentional-design/route-parent-status-overflow.md).

`resolved_refs_message_fits_both_route_status_patches` exercises the two Route processors,
their Kubernetes merge patches and the vendored schemas. It covers missing Services alone
and with every rule rejected. For `route-status-rejected-rule-test-fixture`, the
second generation uses an EdgionPlugins ExtensionRef with an uppercase name. Both
Route schemas admit the name, but both handlers reject the rule during DNS name
validation. A well-formed unsupported target keeps the rule and cannot exercise
this case. Formatter tests cover an exact multibyte fit, overflow,
diagnostic boundaries and reason priority when an error is omitted. All three tests passed
with `cargo test -p edgion-controller --lib resolved_refs_message`. The patch test applies
the wire payload in memory and validates the merged object against the repository schema.
Revisit if the vendored message limit or the shared diagnostic ordering changes.

### Gateway reference diagnostics

For the `res-01-gateway-plugin-annotation-cross-namespace-without-referencegrant`
follow-up, 320 distinct foreign plugin names previously produced 33,278 characters
in Gateway `status.conditions[ResolvedRefs].message`, exceeding the same 32,768
character limit and preventing the entire status patch from being admitted.
[GatewayHandler](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/gateway.rs)
reports each target-independent plugin reference error once and passes individual
target diagnostics to the shared formatter after merging all reference categories.
The native client certificate error comes first when present so its higher-priority
reason retains context. Truncation never determines the reason or changes lookup policy.

The two `gateway_resolved_refs_message_` tests exercise the repeated denial and
500 missing local plugins combined with certificate denial at the handler boundary.
Both passed in the 134-test Controller run filtered by `handlers::gateway::`,
`status_utils::` and `resolved_refs_message`. They do not exercise a live API server.
Revisit when changing annotation parsing,
diagnostic priority, or the Gateway condition schema.

### Gateway listener conflict diagnostics

- `ListenerPortManager::tests::conflict_messages_are_stable_across_registration_order`
  checks exact sorted messages across replacement/insertion orders and cleanup.
- `GatewayHandler` test
  `conflict_status_messages_converge_across_repeated_reconciliation` checks twelve
  successive reconciliations, both with and without a shared PROXY policy conflict.
  HTTP, TCP, and TLS listeners have distinct admission tuples but share a socket.
  Every subsequent status is semantically unchanged, including listener messages.
- These are in-process tests, not API-server admission or live WATCH tests.
  They do not establish that
  arbitrary conflicting controllers or external writers always converge.

Fresh verification on 2026-09-21: 38 Controller `conflict_` tests passed,
including both new regressions. The aggregate-reason assertion was then added
to prove both message branches execute; its targeted rerun passed. The combined
resource-processor suite passed 799 tests. Independent code/knowledge review: LGTM.

Re-evaluate when formatting a condition from unordered collections or changing
listener conflict groups, message semantics, or status comparison.

## Resolution references

- `CAND-P1-1` — unordered conflict messages sustained status-write feedback.
