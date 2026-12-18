# Controller dependencies and requeue

Architecture analysis at f7025a31e for ctrl-proc-05. No runtime changes. [Plan](PLAN.md) · [Call sites](COVERAGE.md) · [Baseline and review state](STATE.json).

**Fix the Namespace watcher coverage gap first. Keep one serial worker per kind. Share the narrow transitions that repeat across handlers and retain the distinct rules that decide who must wake.** A global graph with a single post-success commit loses subscriptions during reads. A global broadcast also turns legitimate reciprocal relationships into repeated work.

## Decisions in order

| Order | Work | Evidence and stop condition |
|---|---|---|
| 1 | [Refresh L4 on Namespace label changes](ARCH-002-namespace-selector.md) | An omitted notification path. Demonstrate both directions with no second source event. Do this independently of refactoring. |
| 2 | [Share Route attachment operations](ARCH-001-dependency-lifecycle.md) | Five callers repeat the same transitions. Compare scheduled keys, status and published attachments. Stop if sharing requires changing when a handler reads or publishes. |
| 3 | [Type ConfigData owners](ARCH-003-config-data-owner.md) | Remove a hand-encoded resource identity without changing the index topology. Compare cleanup cost and exact owner identities. |
| 4 | [Separate Service subscription roles](ARCH-004-service-roles.md) | Isolate mirror key handling. Proceed only if every caller can use the narrow API and policy subscription tests pass. |

## How to read the graph

Subscription and notification point in opposite directions. A Route names a Gateway, but a published Gateway wakes the Route. A separate accepted-listener count change can wake the Gateway back. The two arrows have different predicates. A reverse lookup alone cannot decide either timing or authority.

Paths below are relative to edgion-controller/src. P denotes conf_mgr/sync_runtime/resource_processor and H denotes P/handlers. [Call sites](COVERAGE.md) locates the scheduling lines. The inventory contains 54 direct .requeue() call sites across 27 files, including 39 in 19 handler files. It also tracks wrappers and source events separately.

| Source or transition | Who wakes and why | Owning symbol or file |
|---|---|---|
| FileSystem, etcd, Kubernetes | Runtime apply/delete commits key work. Worker rereads latest source, may synthesize, processes current object or deletes cached generation. When both are absent the worker skips handler processing. Missing sources still trigger Center watch deletion for EdgionConfigData and EdgionPlugins before the cache branch (fed_sync/center_watch/publication.rs:50–65). Initial apply is serial before worker startup. | conf_mgr/conf_center/*/resource_controller.rs, P/processor.rs:507,560–597 |
| Gateway publication or withdrawal | Registered Route kinds, EdgionTls and EdgionAcme on changed listener inputs or withdrawal. Keep edges across target absence. | H/gateway.rs:727–759, P/gateway_route_index.rs:147–210 |
| Route acceptance or reparent | Gateway keys from changed accepted listener pairs plus dropped parents after count replacement. Unchanged pairs alone need no count notification. | P/attached_route_tracker.rs, P/context.rs:145, H/mod.rs |
| TLS and ACME ownership | Replace parents before lookup and wake dropped Gateways. ACME separately gates post-publication scheduler notifications on UID, generation, resolved reference status and selected attachments. HTTP-01 listener eligibility is distinct from Route selectors. | H/edgion_tls.rs:191–233, H/edgion_acme.rs:135–162,221–266 |
| Gateway competition | Shared listener dependents, blockers and PROXY protocol peers use declaration and conflict state. Preserve withdrawal and admission order. | P/listener_port_manager.rs, P/proxy_protocol_listener_policy.rs, H/gateway.rs:691,733,764,800 |
| Namespace labels | Inspect published selector Gateways and their indexed dependents. Current kind filter misses three consumers. | conf_mgr/conf_center/kubernetes/controller.rs:509–616 |
| GatewayClass, EdgionGatewayConfig | Configuration publication refreshes selecting owned raw classes. First publication or withdrawal also wakes Gateways via published class selection. Class publication gates on incarnation, controller and parameter selection. Withdrawal wakes matching raw Gateways. | H/gateway_class.rs:216–335, H/edgion_gateway_config.rs:28–40,136–164 |
| Kubernetes source ownership | Class identity changes can affect many raw kinds. Gateway identity affects child ownership. HTTP/gRPC parent identity affects same-kind dependents. Status and resourceVersion alone do not change this signature. | P/status_ownership.rs:259–315, conf_mgr/conf_center/kubernetes/resource_controller.rs:621 |
| Service after publication/removal | Union ordinary and mirror owners. Separately wake same-key Gateway and fan out to cached Gateways for shared or dedicated address Services. UID and annotation checks happen on address resolution. | H/service.rs:22–59, H/gateway.rs:1932–2082 |
| EdgionBackend | Canonical backend target subscribers on change and deletion, separate from a same-name Service. | H/edgion_backend.rs:61–69,196–208 |
| Route forwarding or parent change | Notify backend policies for old/new target union on reparent, symmetric difference for stable parents, none with no parents on either side. Include unresolved policies. Exclude mirrors. | H/mod.rs:164–233, P/processor.rs:583–586,650–658 |
| Backend policy publication or withdrawal | Changed admission signature wakes five Route kinds for old and new targets. TLS hostname changes separately refresh affected traffic policies including rejected subscribers. | H/policy_ancestor_admission.rs:18–91, H/edgion_backend_traffic_policy.rs:132–177 |
| Competing backend policies | Effective conflict keys or creation precedence change wakes old/new siblings, deletion wakes old siblings. Preserve TLS sections and traffic target types. | H/backend_tls_policy.rs:330–395, H/edgion_backend_traffic_policy.rs:527–610 |
| HTTP/gRPC delegation | Parent naming a newly created child, target and parent changes, level or blocking changes, deletion. Preserve the two separate graphs and self exclusion. | P/delegation_graph.rs:169–456, H/route_delegation.rs, H/http_route.rs, H/grpc_route.rs |
| ReferenceGrant | Register before authorization. Notify owners in affected target namespaces once, or all registered namespaces if unspecified. Dispatcher seeds a dedicated chain. | P/ref_grant/revalidation_listener.rs:215–274, H/request_mirror.rs:85–102 |
| Secret or ConfigMap | Update material store first. Combine raw subscribers, limited namespace aliases and typed frontend CA dependencies. Keep incoming recovery subscriptions on deletion. | H/secret.rs:40–85,161–190, H/configmap.rs:24–67,94–112 |
| Plugin and stream plugin | HTTP plugin owners include Routes, Gateway and config. Stream plugin notifications target Gateway. Preserve raw owner keys and plugin-specific clearing. | H/edgion_plugins.rs:1196–1217, H/edgion_stream_plugins.rs:293–312 |
| EdgionConfigData | Notify registered Gateway, plugin and policy consumers on change and deletion. Trusted list diagnostics have a separate GatewayClass path. | H/edgion_config_data.rs:313–400, H/gateway_class.rs:167–198 |
| LinkSys and credential service | LinkSys deletion takes its subscribers and notifies them. Credential publication/expiry separately wakes plugin consumers, manager results can wake LinkSys. Preserve current-generation checks. | H/link_sys.rs:302–332, services/credential_manager/service.rs:941–954,1517–1585 |
| DNS, EndpointSlice, federation | DNS schedules synthetic EndpointSlice keys. Slice publication feeds Gateway discovery without ordinary Service-consumer revalidation. Center watch can requeue projection work. | services/dns_resolver/service.rs:569, H/endpoint_slice.rs, fed_sync/fed_client/center_watch.rs:170 |
| Startup and leadership | Six cache-ready passes for cross-namespace owners, Gateway secrets, Gateway dependents, class parameters and two delegation graphs. All-serve promotion refreshes cached keys plus raw classes. Leader-only rebuilds. | P/ref_grant/revalidation_listener.rs:115–121, conf_mgr/conf_center/kubernetes/center.rs:1265–1289, P/processor.rs:1107 |

## Scheduling and convergence

1. Independent sources use immediate enqueue. Handlers use HandlerContext::requeue with the extended chain. ReferenceGrant creates its own scoped origin. Preserve those separate entry points. Forbid new handler shortcuts to plain processor or registry requeue during review. Do not add an event bus, second worker, global lock, polling repair or unconditional retry.
2. The default delay is 100 ms. Workqueue::enqueue_after keeps one outstanding timer per key and the first scheduled chain. ReadyQueue::publish keeps the deeper chain on promotion collision, retaining the current one on ties. Ready and delayed work can coexist. Dequeue removes ready membership before processing. One event burst does not imply exactly one execution.
3. context.rs:160–188 drops a cascade at chain depth 20 or when its target already appears five times by default. These are per-chain safeguards. They do not bound a stream of independent events. The accepted ctrl-proc-02 tradeoff allows a missed old Gateway count notification at a limit. No unconditional eventual-repair claim is justified.
4. Prefer an input comparison at each feedback boundary. Examples are listener inputs versus counts, policy signature versus Route targets, sibling precedence versus status and raw ownership signature versus status writes. Keep level and self checks for delegation. Do not gate every publication on object equality. Dependency work can be necessary even for equal transport output.
5. Keep the current publication order. on_change precedes cache save. after_publish sees the new cache. on_delete runs before removal and after_unpublish observes absence. Material stores may already be updated in parse. Keep raw identity for ownership, processed data for derived decisions and worker-ordered status writes. Never wait for another worker, hold an index lock over scheduling or call an API from a handler.

## Safety and acceptance

- Keep resource identities and roles only. A subscription grants no read permission. Validate the field identity first. Retain valid denied or missing dependencies before reads. Keep EGC administrative TLS material separate from cross-namespace grants. Preserve controller-derived field clearing, secret masking in admin output and the existing conf_sync transport.
- Existing TriggerChain display and reference debugging can print identifiers. Do not widen them. No credentials, contents, resolved certificates, hashes of material, raw labels, policy bodies, full objects or sensitive errors in new notifications or diagnostics. No per-key metric labels or request-path tracing. Keep logging in its owning binary and Gateway traffic observations in the access log. Test sentinel values against error, debug, status and admin output.
- Test positive and negative work. Verify no extra scheduled keys for unchanged listener input, weight-only edits, unchanged siblings, mirror-only ancestry and status echoes. Exercise denied-to-valid recovery, missing-to-created, parent swaps, coalesced delete/recreate, rejected first generation, filtered withdrawal, equal names across kinds and epoch reset. Use barriers for concurrent publication before first read and after count replacement. Assert status and actual transport, not only queue length.
- Check depth 19/20 and previous occurrences 4/5, duplicate timers, ready collision at equal and unequal depth, reentry during processing and closed channels. Stop external events and drain ready, delayed and in-flight work. Healthy reciprocal paths should stabilize without hitting the limit. Test intentional limit drops separately. Run applicable watcher, Route worker and real Gateway API conformance and dynamic tests before implementation acceptance. Compare per-kind status, listener identity, hostnames, grants, backend selection and traffic. No CRD, protocol, permission or default changes in the structural proposals.
- Do not remove policy raw scans, ownership scans or shared-address fan-out based on static call counts. Measure visited keys, scheduled work, queue drain time, allocations and lock hold time on synthetic fixtures before adding any index. Keep listener arbitration, counts, delegation and conflict state specialized.

## Evidence limits

The earlier targeted Controller test filters returned 8 and 57 passing tests with possible overlap. They do not reproduce the Namespace gap. No implementation, conformance run, throughput benchmark or full source audit is claimed. This is a scoped trace of the dependency and scheduling paths. The original finding remains open.

Relevant decisions under skills/04-review include handler-requeue/mandatory-design/handler-requeue-rule, its regression guards for grant ordering and section-aware policy discovery, and intentional decisions for trigger limits, sibling discovery, ConfigData and class ownership. The older cpu-memory/review-evidence/bidirectional-ref-manager-no-gc-not-memory-leak account of clearing Secret incoming references is historical. Current secret.rs and secret_test.rs preserve them across target deletion. Do not copy the old cleanup guidance. No knowledge page was changed in this analysis.

## Worker scenarios for implementation review

The unit tests below are starting points. New checks belong with the corresponding tests under edgion-controller/tests/unit/conf_mgr. They were not added in this review.

| Starting point | Distinguishing check |
|---|---|
| source_lifecycle_tests.rs and gateway_test/route_refresh_tests.rs | A label-only WATCH event removes and restores each valid L4 attachment. Observe the actual downstream route projection and counts, not a manually invoked status recalculation. |
| parent_edges_precede_gateway_reads_and_old_counts_clear_before_requeue | A publication between lookup and final replacement reaches the Route. Each old Gateway sees updated counts when woken. Include TLSRoute and all rejection paths. |
| coalesced_service_ai_retarget_requeues_dropped_policies_and_restores_mirror_role | One apply replaces old parent and backend. Both policy groups converge. Compare old and new keys before coalescing so duplicates are visible. |
| mirror_dependents_requeue_only_after_service_visibility_changes | Delete and recreate a Service used in both roles. Preserve ordinary policy subscriptions even for ineligible targets. A mirror-only edit never creates a policy ancestor. |
| waf_bare_owner_keeps_raw_wake_key_and_cleans_retargeted_edges | The raw offline owner wakes under its original key. A same-name default-namespace sibling is distinct. A later type change clears outgoing subscriptions. |
| secret_test.rs and configmap_test.rs | Delete and recreate sources with matching names across kinds. Bare Secret aliases include EdgionTls and EdgionAcme, while bare ConfigMap aliases do not. Preserve both frontend CA kinds and verify denial before any material read. |
| workqueue_test.rs and status_persistence_tests.rs | Enqueue while processing, collide a delayed promotion with a ready key, then deliver a status echo. Assert the selected chain and absence of new ownership fan-out. |

A useful adversarial fixture is two shape-valid WafPolicy objects whose bundle references name each other. Both targets have the wrong type. H/edgion_config_data.rs:222–255 registers recovery dependencies before the type check and excludes only a direct self edge. Its on_change can notify the other object again. Verify whether a real worker reaches the cascade limit and that changing one target into a valid bundle still wakes the other. This is a test hypothesis, not a reproduced infinite loop. Do not suppress all wrong-type subscriptions or reset the chain to force progress.
