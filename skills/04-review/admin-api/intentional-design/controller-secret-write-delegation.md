---
name: controller-secret-write-delegation
description: Review the trust boundary for Controller tokens and federated Kubernetes Secret writes.
knowledge_type: intentional-design
---

# Controller Secret write delegation

## Conclusion and scope

On 2026-12-19 the operator chose to keep the current authorization and logging
behavior and document its limits. Reserve Controller Admin API credentials
for platform administrators and trusted automation. Use Kubernetes identities
and namespace RoleBindings for teams that require isolation. See the
[operator guidance](../../../../docs/en/ops-guide/federation-rbac.md#scope-of-kubernetes-secret-writes).

## Rationale and evidence

The local token and federated Center routers share `api/authz_middleware.rs`.
`CenterPolicy::permits` matches verbs and kinds. The admin token has both
wildcards. The default Center policy excludes Secret, but explicit grants
can allow writes. A policy denial stops before the handler. The CLI's
`-n` or manifest namespace selects a target without restricting the token.

In `edgion-controller/src/api/namespaced_handlers.rs`, create, update and
delete use the Controller's writer. In Kubernetes mode,
`KubernetesStorage::dynamic_api_and_resource` enforces the shared
`watch_namespaces` filter. An empty list covers all namespaces. The shipped
[ClusterRole and binding](../../../../cicd/deploy/kubernetes/controller/rbac.yaml)
grant the Controller ServiceAccount cluster-wide Secret writes. Kubernetes
checks that identity. [HTTP read masking](../regression-guards/controller-secret-views.md)
prevents replay of diagnostic views but leaves authorized writes possible.

## Alternatives and limits

Keeping the existing API preserves trusted CLI and automation workflows
without a second namespace policy or Kubernetes user mapping. A token with
`update Secret` can request changes across every namespace the Controller
can update within the shared filter. Successful write logs identify the
operation and target, but lack the caller attribution available on policy
denials. This limitation was accepted for this audience.

Removing HTTP writes and narrowing deployment RBAC are separate decisions.
Before reducing ServiceAccount permissions, account for `services/conf_sync_ca`,
`services/acme` and `services/credential_manager`. The latter two can need
Secret writes outside the Controller namespace.

## Verification and re-evaluation

104 targeted Controller tests passed, including admin wildcard deletion,
default Center Secret exclusion, request classification, denial, redacted
view replay and the dedicated RegionRoute Watch boundary. Namespace filter
coverage used ConfigMap listing. The write path and log fields were inspected
in source. No live cluster or etcd writes were performed.

Revisit before onboarding tenant users, requiring per-caller audit records,
changing the credential model or expanding the Controller's writable scope.

## Resolution references

- `ctrl-svc-01` (P2), Kubernetes Secret write delegation accepted with documented limits.
