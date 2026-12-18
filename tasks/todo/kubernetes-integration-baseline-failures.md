# Investigate Kubernetes integration failures outside ResponseCache

Compare the unfiltered three-replica Linux arm64 run at `825d7b191`
(`20261218T080646Z-27607`, 254 passed, 16 failed, 5 skipped) with
`20261218T041506Z-57230` (256 passed, 14 failed, 5 skipped). Both used the
full Kubernetes runner. The two ResponseCache failures were separately
[rechecked after fixture corrections](../../skills/04-review/http-body/regression-guards/bounded-response-cache-capture.md#dynamic-origin-counts-across-replicas).
The following failures still need independent diagnosis.

- Both runs failed HTTPRoute Basic and Transport, TCPRoute GeoRestriction,
  and EdgionPlugins ForwardAuth, RegionRoute, Dsl and Guardrail.
- DslQueryLookupDynamic returned `client_not_registered` for the Redis
  observation delete. Check LinkSys registration before the first operation.
  ConditionRefsDynamic expected trusted RealIp 203.0.113.77 and saw the
  test-client Pod IP 10.244.0.30. Check peer trust after fixture publication.
- SharedHttpPolicyAdmission did not recover HTTPS after Secret arrival.
  ExtProcTlsPolicyRecovery failed on resource discovery for
  `edgiongatewayconfigs` during restore. Check the served resource name.
- DelegationParentRefGatewayCollisionGrpc timed out on unexpected SayHello
  metadata in the initial phase, also in local run `testing_20261218_164247`.
- Only the newer run failed isolated plugin_policy (initial mock connection
  refused) and HttpRouteNamedParameterPrecedence (alias 250 absence check).

Reproduce each failure in isolation and in the full runner before assigning
causes. Require the original assertions and successful fixture restoration.
