---
name: kubernetes-dynamic-scenario-inventory-parity
description: Use when changing local dynamic scenarios or Kubernetes integration execution coverage.
knowledge_type: regression-guards
---

# Kubernetes dynamic scenario inventory parity

## Conclusion and scope

The Kubernetes full integration run executes the IDs in
`k8s_dynamic_scenarios.tsv` through `run_k8s_dynamic_scenarios.sh`, in addition to
the directly invoked AI backend policy scenario. A local dynamic scenario needs
an executable Kubernetes entry or a specific, evidence-backed scope exception in
`k8s_suite_scope_exceptions.tsv`. An entry requires reachable listeners, real
Kubernetes fixtures, and the original scenario assertions; a row alone is not
coverage. The same inventory check also compares static, isolated, and final
gates.

## Rationale and evidence

`test_client.rs::EXPECTED_DYNAMIC_SCENARIO_IDS` is the canonical local ID set.
`validate_suite_parity.sh` compares it with the Kubernetes manifest and direct
calls. The Kubernetes runner invokes the dynamic helper in full-run mode and
fails on an incomplete result protocol. The helper restores each scenario's
declared reset directory, waits for the named primary resource to reach the
Gateway, and invokes `test_client --dynamic-scenario <id>` in the client pod.
The source tasks `k8s-dynamic-scenario-inventory-parity` and
`complete-k8s-dynamic-scenario-parity` recorded missing dynamic IDs. At
implementation time, the live inventory had twelve gaps; a
concurrent HEAD update also introduced `PreflightPolicyHotReload`. The execution
manifest now includes those supported scenarios. The static
`EdgionPlugins/DslTerminate` selection was also added to the Kubernetes suite
array to close the parity gate.

## Boundaries and limits

`AcmeGatewayRefOwnership` remains an explicit exception because its phases
inject challenge ownership and expiry through ACME resource status. Ordinary
Kubernetes apply cannot write the status subresource, and the current helper
has no status patch phase. This row does not represent executed Kubernetes assertions.
The pre-existing `EncryptedActiveHealthChecks` exception has a separate local
certificate and listener boundary.

The current implementation adds an independent Go processor Pod with generated
TLS material and an admin observation endpoint, registers
`ExtProcTlsPolicyRecovery`, and registers the three private GatewayClass
scenarios after Controller selection changed to `controller_name`. It also
adds `WasmRuntimeOwnership` fixtures and a Gateway-mounted Wasm test artifact.
On 2026-09-23, current local arm64 Controller, Gateway, and test-client images
passed the six originally missing dynamic scenarios plus `L4TimeoutHotReload`,
`PreflightPolicyHotReload`, and `WasmRuntimeOwnership` in OrbStack Kubernetes.
`PluginPolicyDynamic` exercised distinct `pp-a` and `pp-b` class parameters and
all original phases. The GatewayClass reporting regression passed matching
publication, update, recreation, and foreign-controller isolation. The final
cache-residue gate passed. Controller and Gateway Pod UIDs stayed fixed with
zero restarts across the dynamic phases. The parity inventory passed at 55/55.
The bulk static fixture apply stopped in `Status/` when the local Service IP
range filled; the targeted dynamic runs restored their own initial fixtures
after freeing test-owned, unrelated Services. This live evidence covers the
listed dynamic scenarios, not a full static suite run.
The cache-residue gate deletes configuration objects by design. After it ran,
the test namespaces were removed and the saved four Service specs, two
ConfigMap data maps, two Deployment specs, and four CRD specs were restored
exactly. The original Controller, Gateway, and unrelated Redis Pods became
Ready again. Run cache residue only after other live assertions and restore
from a pre-run snapshot when using an existing developer cluster.

The exact fixture constraints and removal conditions are recorded in
[Kubernetes dynamic fixture boundaries](../compatibility-constraints/kubernetes-dynamic-fixture-boundaries.md).

## Verification and re-evaluation

The initial static inventory and helper checks passed, but they did not execute
the scenarios. A later live `orbstack` run built local arm64 images and passed
`CorsValidation`, `DslTerminateDynamic`, `HttpRouteNamedParameterPrecedence`,
`HttpRoutePathPrefixTrailingSlash`, `LinkSysDisabledTls`,
`LinkSysProviderReplacement`, `RateLimitLocalOverflowDynamic`,
`TlsRouteAttachments`, and the subsequently added `AiGuardOrderingDynamic`.
The static `EdgionPlugins/DslTerminate` suite passed all four assertions after
its Kubernetes HTTP contract fixtures were added. The full prepare could not
finish because the cluster Service IP range filled during bulk fixture apply;
the focused runs used the deployed stack and each scenario's reset fixtures.
The earlier private GatewayClass attempts failed under the former
single-class controller deployment. That result is historical and does not
verify the current multi-class implementation. Re-run inventory parity and
the registered scenarios against current images whenever the runner, manifest,
or Controller class selection changes.

### Shared AI listener and Guardrail deadline

For `kubernetes-integration-baseline-failures`, the static Guardrail suite
and dynamic AiBackendPolicyIntegration share HTTP port 31945. Initial
publication includes both Gateways even in a filtered run. Keep the default
listener on `ai-gateway`. The [policy Gateway](../../../../edgion-tests/k8s/conf/EdgionBackend/PolicyIntegration/DynamicTest/00_Gateway_policy-integration.yaml)
needs distinct exact hostnames for both the normal and missing-backend
Routes from [the scenario](../../../../edgion-tests/src/client/dynamic/scenarios/ai_backend_policy_integration.rs).
Two listeners without hostnames trigger [shared listener rejection](../../listeners/regression-guards/listener-protocol-compatibility.md).

On a three-replica Linux arm64 kind cluster, both Gateways reported
`ListenerConflict` and all 12 Guardrail cases failed to connect. After
separating the listeners and restarting the Gateway, 11 passed. The remaining
case reproduced the historical 404 because the [Kubernetes fixtures](../../../../edgion-tests/k8s/conf/EdgionPlugins/Guardrail/resources.yaml)
lacked the `guardrail-hold-request-timeout` HTTPRoute and EdgionPlugins.
Adding both brought the same suite to 12/12. The 200 ms route deadline must
expire before the 500 ms test decision and 2 s plugin budget. The [original
test](../../../../edgion-tests/src/client/suites/edgion_plugins/guardrail/guardrail.rs)
checks 504, no held SSE markers and one canonical decision per protocol
across replicas.

The standard runner also passed Guardrail 12/12 after preparing the updated
fixtures (`gr-xvped0-after`) and in the unfiltered run (`gr-xvped0-full`).
AiBackendPolicyIntegration passed separately (`gr-xvped0-policy`). Its
unfiltered run timed out on an Admin PUT and reported cleanup failures during
a Controller leadership change. The later `inv120126-full` run passed the AI
scenario. A 503 while the Controller reinitializes does not establish a
listener fault. Check lease continuity, Admin writes and removal of temporary
resources separately. Recheck both suites when listener identities, scenario hosts, backend
names or timeout budgets change.

### Dynamic fixtures and isolated metrics

The missing registrations in `kubernetes-suite-inventory-gaps` left three
dynamic scenarios and one isolated script out of the Kubernetes run.
`AuthClaimHeadersDynamic` shares the JWT directory with `JwtClaimHeadersDynamic`
but needs its own signing Secret, route and plugin generations. The two
scenarios check different claims. `OidcSessionExpiry` uses the existing
SessionExpiry fixtures. The client checks route absence during cleanup
before the helper restores the initial resources.

`DownstreamEcdhCurves` needs both SNI names on Gateway Service port 32006,
the generated edge certificate and the selector-backed test-http Service.
Use the served EdgionTls v1 API and retain the malformed curve update, the
last valid policy, established connection probes and final restoration.
The isolated `metrics_lifetime` Job needs the HTTPRoute/MetricsLifetime
directory in its image. The canonical script owns its own short-TTL Gateway,
so the shared Gateway keeps its normal metric policy.

On 2026-12-29 the parity validator and its regression test passed. With
three test-server replicas on Linux arm64 kind, all three targeted dynamic
scenarios passed. Controller and Gateway Pod UIDs stayed fixed with zero
restarts. Readback confirmed the initial claim destinations and P-256
with no EdgionTls overrides. The dedicated Job reported PASS and its
namespace was removed. This verifies the four additions in isolation.
Recheck when fixture paths, TLS policy generations, listener exposure or
isolated image packaging changes.

### Executable fixtures in the client and isolated images

`kubernetes-integration-baseline-failures` exposed several ways a registered
suite could never reach its assertion. Recheck these boundaries when changing
the test images, listeners, or fixture publication.

- The Basic host `nil-ready.example.com` needs its own route and a selector
  Service. Kubernetes supplies readiness. See the [discovery guard](../../backends/regression-guards/endpoint-slice-ready-condition-semantics.md)
  for the separate missing-condition proof.
- The static test client has no checkout at its build-time manifest path.
  Embed the TCP GeoRestriction chain collections, render the prepared peer
  in the Pod, and apply the same collection during cleanup. Keep the exact
  match, miss, and consumer restoration checks.
- The ForwardAuth retry Service needs two Ready endpoints. Only the live Pod
  starts the auth listener on 30040. The other Pod serves health on 30001.
  A missing host returned 404 for all six probes. RegionRoute's nonlocal
  failover needs the deny-loopback listener: connection refusal on the
  permissive shared listener does not prove policy rejection.
- DSL's static publisher and executor require both Secrets, plugins and
  HTTPRoutes. A successful Redis observation alone did not prevent a 404
  instead of 401. Direct binary writes must use the same Redis endpoint and
  test credentials as the selected LinkSys. The observation API accepts text.
  At `825d7b191`, the observation URL contained `default_redis-test` but the
  Kubernetes LinkSys belonged to `edgion-default`. The existing
  `redis_namespace()` selects that namespace for the first delete. The
  historical registration error did not require adding a delay.
  Keep the [compression variation](../../http-body/regression-guards/bounded-response-cache-capture.md#dynamic-origin-counts-across-replicas)
  on every query executor generation.
- In Transport's streamed trailer cases, the origin must first record request
  data for the same trace. Sending trailers immediately could close the upstream
  after headers alone. Preserve the 400, partial body, single attempt and no
  forwarded trailers or clean EOF assertions. The separate [H2 stall proof](../../h2-grpc/regression-guards/h2-writer-capacity-stall-after-response.md)
  observes cancellation within the original request budget.
- For `plugin_policy`, FileWatcher primes `Kind_namespace_name.yaml` and
  `Kind__name.yaml`. Copying source filenames left zero startup Gateways.
  Stage resource identities from the actual YAML before starting Controller.
  [Listener creation](../../listeners/intentional-design/gateway-recreation-requires-restart.md)
  cannot be established by a successful subsequent route apply.
- For `proxy_protocol_policy_lifecycle`, the inherited soft descriptor limit
  was 1,073,741,816. The socket inspection alone took over two minutes and the
  Job exceeded 480 seconds. Limiting only the inspection subprocess to 65,536
  returned the same wildcard socket immediately. Both isolated Jobs reproduced
  independently and in the unfiltered run, then passed together after repair.

On Linux arm64 with three test-server replicas, focused release runs passed
Basic, TCP GeoRestriction, ForwardAuth, RegionRoute, DynamicExternalUpstream,
Dsl, Transport (157 executed and 12 explicit unsupported combinations),
AiBackendPolicyIntegration, BackendTLS, FrontendValidation, mtls_failclose
and BothAbsentParentRef. The same topology passed DslQueryLookupDynamic,
ConditionRefsDynamic, DelegationParentRefGatewayCollisionGrpc,
SharedHttpPolicyAdmission, ExtProcTlsPolicyRecovery and
HttpRouteNamedParameterPrecedence. The primary and secondary proxy lists were
restored and no capacity aliases remained.

The subsequent unfiltered three-replica Linux arm64 release run
(`invrel120126-full`, `--full-test`) passed all 276 executed suites. The five
existing TLSRoute termination skips remained explicit. All 78 manifest
scenarios, the separate AI policy scenario, 12 isolated scenarios and four
final gates passed, including the staged cleanup and CacheResidue validator.
Controller and Gateway Pod UIDs and restart counts were unchanged. The earlier
debug run reproduced a lease renewal timeout and a 503 during staged cleanup.
The release result does not establish that lease loss cannot recur under load.
Recheck admin deadlines, lease continuity and fixture restoration together if
those failures return. Preserve the original test budgets and assertions.

## Resolution references

- `k8s-dynamic-scenario-inventory-parity` — confirmed test coverage gap; supported
  scenarios registered and narrow unsupported boundaries documented.
- `complete-k8s-dynamic-scenario-parity` — the later inventory pass also
  registered supported Kubernetes fixtures and the static DSL terminate suite.
