# Restore Kubernetes suite inventory parity

## Meta

| Key | Value |
|-----|-------|
| Created | 2026-12-28 |
| Status | pending |
| Type | bugfix |
| Priority | P2 |
| Issue | N/A |

## Scope and evidence

At `5fec566d6`, `bash edgion-tests/k8s/scripts/common/validate_suite_parity.sh`
exited 1. The original and modified Gateway stability runners produced identical
inventories. The missing canonical entries are:

- Dynamic `AuthClaimHeadersDynamic`, `DownstreamEcdhCurves` and
  `OidcSessionExpiry` from `edgion-tests/src/client/test_client.rs`.
- Isolated `metrics_lifetime` from
  `edgion-tests/integration/scripts/integration/run_integration.sh`.

## Acceptance

Follow the [inventory contract](../../skills/05-testing/02-k8s-integration-testing.md#10-canonical-inventory-parity).
Verify each scenario's Kubernetes prerequisites, executable registration,
original assertions and cleanup, or document a justified scope exception.
Do not weaken inventory detection. Run both `validate_suite_parity.sh` and
`tests/validate_suite_parity_test.sh` under `edgion-tests/k8s/scripts/common/`
and exercise each added registration against Kubernetes.
