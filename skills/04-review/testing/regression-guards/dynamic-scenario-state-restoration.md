---
name: dynamic-scenario-state-restoration
description: Review ordinary-error restoration in shared dynamic scenarios and distinguish lifecycle tests from live recovery evidence.
knowledge_type: regression-guards
---

# Dynamic scenarios own restoration

BasicAuthDynamic, BasicAuthDynamicGrouped, BodyDynamic, BtlspRefFlap,
CanaryHotSwap, RateLimitLocalDynamic and ConditionRefsDynamic establish their initial fixtures before
polling business behavior. Each captures setup/transition errors before entering
its own restoration block. This includes a directory apply that changed some
resources before returning an error. The shared apply helper remains fail-fast;
restoration instead attempts each independently owned resource separately.

Body restores both the shared gateway policy and its original plugin. Its
existing `restored` phase still tests the updated plugin after lifting the cap;
completion additionally polls the original `initial` behavior. Canary restores
both selector and plugin; stable routing alone cannot establish that the updated
release-track dye disappeared. Its initial suite checks original stable dye and
absence of release-track dye as well as the original backend assertion.

ConditionRefs restores all five current Secret/IP-list resources independently.
Secret and live-IP recovery are checked independently of the RealIP group.
Trusted primary RealIP can mask a stale secondary, so `secondary-restored`
additionally reads that non-secret resource's authored spec through the existing
Admin endpoint. It does not infer secondary recovery from trusted traffic.
Controller-owned currentStatus is excluded and absent enable is normalized to
its true schema default; all other spec content must equal the initial fixture.

For `kubernetes-integration-baseline-failures`, the Kubernetes primary and
updated secondary still trusted only loopback. With the same forwarded header,
the plugin echoed the client Pod IP while the global route accepted
`203.0.113.77`. Use the Kubernetes RealIp fixture's private networks in those
two trusted phases. Keep the initial secondary, trust withdrawal, deletion
and spec readback distinct. Revisit this if the test Pod network changes.

The owner returns both the original failure and restoration errors. A failed
restoration after otherwise successful transitions is still a failed scenario.
An unavailable reset prerequisite suppresses only its dependent business check;
it does not prevent other reset attempts or independent checks. These guarantees
cover ordinary returned errors while the future runs, not cancellation, panic,
process death, unavailable infrastructure or concurrent mutation by another owner.
Outer local/Kubernetes topology cleanup retains its separate responsibility.

For `SharedHttpPolicyAdmission`, an interrupted duplicate-host phase can
leave `shared-policy-duplicate` on a reused topology. Applying A and B alone
then keeps B conflicted until the initial compatible phase times out.
Use the same idempotent peer deletion and fixture restoration at entry
and exit. Check publication of the duplicate only in the duplicate phase
and require absence in the other shared phases. Revisit this if reset
ownership moves to the outer runner.

The shared Gateway fixtures and echo TCPRoute form one compatibility
check, but each can be written independently. Applying A and B as one
YAML stream skipped B after an A write failure and could leave B's
listeners withdrawn. Restore each from its own bootstrap file and
combine the results before checking traffic. Keep ordinary YAML apply
fail-fast.

For these listener scenarios, delete temporary objects using the same
Controller endpoint and client as `ScenarioCtx::apply_dir`. Without an
explicit Admin URL, a custom `--target-host` changes the traffic host
while the apply client still targets loopback. Deriving the cleanup URL
from the traffic host could therefore leave the applied object behind or
delete a different environment's fixture. Keep the five-second deadline,
404 handling and independent attempts. Recheck when client selection changes.

On macOS on 2026-12-23, after a successful run, adding the duplicate
made both shared listeners report `ListenerConflict`. The first rerun
on the same Gateway process passed and left no checked cache residue.
The operation recorder initially saw only the combined Gateway apply
and route apply. After splitting the fixtures, all 72 selected dynamic
tests passed, including single and combined reset failures in both trees.
The recorder tests the sequence and error reporting without sending a PUT.
The endpoint regression initially failed to remove the duplicate when the
traffic target had no Admin service. The listener unit tests now record
the selected Controller and resource keys without creating a cleanup client.
They exercise the deletion loop with scripted outcomes and open no sockets.
All 73 selected dynamic tests passed with these network-free listener tests.
In a separate local integration check, the real test client targeted a
loopback Controller with a different traffic host and no Admin URL override.
After a missing PID file, the Controller received the duplicate DELETE
(404), Gateway A PUT (500), then Gateway B and echo route PUTs (200).
Both the original error and the failed A reset reached the caller.

## ExtProc shared TLS reset in Kubernetes

`ExtProcTlsPolicyRecovery` uses the cluster-scoped `integration-shared-defaults`
owner. In both full runs from `kubernetes-integration-baseline-failures`,
the initial reset and exit retry used a resource name inferred from the kind.
Discovery failed before the scenario could run. The [CRD](../../../../config/crd/edgion-crd/edgion_gateway_config_crd.yaml)
serves `edgiongatewayclassconfigs.edgion.io`. In `restore_scenario_initial`,
apply the empty owner to recreate it if missing, then merge-patch only
`spec.outboundTls` to null. Empty server-side apply can leave another
manager's TLS policy in place.

`run_k8s_dynamic_scenarios_test.sh` now checks the recorded patch against the
CRD's `metadata.name`. This failed with the old command and passed with the
corrected resource. An isolated kind API server reproduced the discovery
error and retained the seeded TLS policy before the fix. Afterward the reset
removed the policy, preserved `spec.server.enableCompression`, tolerated a
second reset and recreated a deleted owner. That check covered Kubernetes
writes and fixture readback only. In the later three-replica Linux arm64
release run, the targeted scenario passed its Gateway convergence and TLS
phases. Readback showed no remaining `spec.outboundTls`. Recheck the [full scenario](../../../../edgion-tests/k8s/conf/EdgionPlugins/ExtProc/DynamicTest/)
when the CRD identity or shared owner lifecycle changes.

## Topology and regression evidence

Body and Canary have different initial fixture filenames in the local and
Kubernetes trees. Their explicit pairs require exactly one existing candidate.
Missing or ambiguous fixtures fail rather than silently skipping restoration.
Other owned reset paths match both trees. No mode inference from the directory
name is valid: the Kubernetes runner stages its own tree at the normal integration
root inside the pod.

`edgion-tests/tests/unit/client/dynamic/restoration_test.rs` drives the actual
scenario futures with per-context, test-only operation interception. It covers
setup/transition errors, independent reset attempts, cleanup-only and combined
errors, recovery-barrier errors, original phase ordering, and both fixture trees.
Scenario-local tests cover missing/ambiguous filename pairs and reject stale
secondary specs. Canary tests reject stable routing with stale release-track dye.
These tests are network-free orchestration/predicate evidence, not proof of live
Controller publication, gateway behavior or Kubernetes ACK execution.

Run `cargo test -p edgion-tests --lib dynamic::` and
`cargo test -p edgion-tests --lib canary::dynamic::restoration_tests`.
Live acceptance requires consecutive direct invocations without preload between
them, mutation failure injection, and original business checks before another
scenario establishes fixtures. Consult the implementation verification record
for actual executed checks and remaining gates; no historical run is implied here.

Kubernetes ACKs may repeat existing phase names. A scenario with an inventory
file requires a row for every emitted phase; absence of the file is separately
allowed. Canary retains initial/final inventory rows; ConditionRefs currently
has no inventory file. Re-evaluate this boundary when adding an inventory or
changing recovery phases, resources, fixture names, or masking relationships.

## Resolution references

- `CAND-B-1` — clear the temporary HTTP duplicate before polling the first
  shared policy phase on a reused topology.
- `CAND-B-2` — attempt both Gateway resets and the echo route separately.
- `CAND-B-3` — use the apply Controller for listener fixture cleanup.

- ARCH-264: scenario-owned establishment and restoration for the original six IDs.
- gw-plugin-04: RateLimitLocalDynamic restores missing-key Allow after testing
  [zero interval rejection](../../rate-limit/regression-guards/local-interval-validation.md)
  and missing-key Deny.
- Authority: [integration testing](../../../05-testing/01-integration-testing.md)
  and [dynamic Secret fixture discipline](../mandatory-design/dynamic-secret-fixtures-must-be-tracked.md).
