---
name: kubernetes-prepare-readiness
description: Use when changing prepared runtime reuse checks or their standalone fixtures.
knowledge_type: regression-guards
---

# Kubernetes prepare readiness fixtures

## Conclusion and scope

The standalone test extracts `verify_prepared_runtime_readiness` from
`edgion-tests/k8s/scripts/run_k8s_integration.sh` without the runner's global
initialization. It supplies its own temporary `CONF_ROOT` and fake kubectl.
Only reaching the final success message permits a successful exit.

## Rationale and evidence

Without that root, Bash 3.2 returned zero after an unbound variable stopped
the test. With the real root, the mock lacked the OpenLDAP mTLS Service.
`verify_service_manifest_ports` compares name, port, targetPort and protocol
from the manifest against live JSON. The fixture supplies `ldaps-mtls`,
33637, 636 and TCP for `edgion-test/edgion-test-openldap-mtls`. Removing
only the live port must fail readiness and report that exact tuple.

## Alternatives and limits

Keep the runner's readiness requirements intact. The test checks ten rollouts,
three endpoint inventories and the `assert-prepared` helper invocation.
It separately stubs readiness for `should_run_prepare` recovery decisions.
It does not exercise a live cluster or an LDAP handshake.

## Verification and re-evaluation

`bash edgion-tests/k8s/scripts/common/tests/prepare_runtime_readiness_test.sh`
reached the final OK with an unset, valid or nonexistent inherited root.
Injecting an early zero exit or unsetting the root before readiness returned
nonzero. Recheck fixtures when runner dependencies or Service ports change.

## Resolution references

- `k8s-prepare-readiness-openldap-fixture` (2026-12-19) — fixed standalone test coverage.
