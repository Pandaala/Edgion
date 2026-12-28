# Investigate Kubernetes integration failures outside ResponseCache

Compare the unfiltered three-replica Linux arm64 run at `825d7b191`
(`20261218T080646Z-27607`, 254 passed, 16 failed, 5 skipped) with
`20261218T041506Z-57230` (256 passed, 14 failed, 5 skipped). Both used the
full Kubernetes runner. The two ResponseCache failures were separately
[rechecked after fixture corrections](../../skills/04-review/http-body/regression-guards/bounded-response-cache-capture.md#dynamic-origin-counts-across-replicas).
The following failures still need independent diagnosis.

- Both runs failed HTTPRoute Basic and Transport, TCPRoute GeoRestriction,
  and EdgionPlugins ForwardAuth, RegionRoute and Dsl. The separate
  [Guardrail fixture correction](../../skills/04-review/testing/regression-guards/kubernetes-dynamic-scenario-inventory-parity.md#shared-ai-listener-and-guardrail-deadline)
  passed all 12 cases separately and in the unfiltered three-replica run.
- DslQueryLookupDynamic returned `client_not_registered` for the Redis
  observation delete. Check LinkSys registration before the first operation.
  ConditionRefsDynamic expected trusted RealIp 203.0.113.77 and saw the
  test-client Pod IP 10.244.0.30. Check peer trust after fixture publication.
- SharedHttpPolicyAdmission did not recover HTTPS after Secret arrival.
- ExtProcTlsPolicyRecovery hit a [reset discovery error](../../skills/04-review/testing/regression-guards/dynamic-scenario-state-restoration.md#extproc-shared-tls-reset-in-kubernetes)
  in both runs. The corrected reset passed isolated Kubernetes API checks.
  Verify Gateway convergence, original TLS assertions and final restoration
  in the targeted scenario and the unfiltered three-replica runner.
- DelegationParentRefGatewayCollisionGrpc timed out on unexpected SayHello
  metadata in the initial phase, also in local run `testing_20261218_164247`.
- Only the newer run failed isolated plugin_policy (initial mock connection
  refused) and HttpRouteNamedParameterPrecedence (alias 250 absence check).

Additional evidence from `gr-xvped0-full` (Linux arm64, three test-server
replicas, binaries built at `f95aa87a4`):

- AiBackendPolicyIntegration passed in isolation and removed its temporary
  resources. In the unfiltered run the Admin PUT for the missing-target
  policy timed out and cleanup returned 503s. Both Gateways were programmed.
  Check the Controller lease renewal failure at 08:06:45 UTC on 2026-12-28
  and verify restoration before attributing the failure to a listener.
- Recheck the isolated proxy_protocol_policy_lifecycle deadline (exit 124),
  Gateway TLS/BackendTLS and FrontendValidation, and EdgionTls mtls_failclose
  and BothAbsentParentRef. The static Dsl failure now reports 404 instead
  of the expected 401 after Redis setup.

Reproduce each failure in isolation and in the full runner before assigning
causes. Require the original assertions and successful fixture restoration.
