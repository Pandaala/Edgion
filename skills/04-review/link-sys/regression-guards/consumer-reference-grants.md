---
name: consumer-reference-grants
description: Review cross-namespace authorization and revocation for fixed Redis and Webhook LinkSys consumers.
knowledge_type: regression-guards
---

# Cross-namespace Redis and Webhook consumers

## Conclusion and scope

Follow the [fixed LinkSys consumer contract](../../../01-architecture/05-resources/11-reference-grant.md#fixed-linksys-consumers).
Authorization belongs to the resource holding the reference. It is independent
of permission to attach plugins or to read a connector's own Secrets.

## Rationale and evidence

In res4-04, source identity and snapshot checks still let the Gateway
construct a runtime for a foreign key without a target-side decision.
`LinkSysConsumer::bind_link_sys_grants` now rebuilds decisions from active
fields. Controller handlers register even denied targets for revalidation.
The Gateway's HTTP, Stream and Backend field adapters check the exact target
and owner revision before cache reuse or provider access. Denial seals HTTP
execution, denies the stream or withdraws the backend. A Redis availability
fallback cannot override a denial.

## Limits and verification

Revocation applies to new views after reconciliation and publication. Existing
in-flight snapshots retain their original lifetime. The owner revision detects
stale binding within trusted sync data. It cannot authenticate a sender.
Recheck this boundary when changing transport, plugin retention, entry caches,
Grant requeue, field grammars or the set of LinkSys consumers.

The targeted tests passed for `fixed_link_sys_grants_rebind_all_consumer_kinds_at_unchanged_generation`,
resource round-trip and target drift, both DSL stages, cached stream execution
and backend withdrawal. The local `LinkSysProviderReplacement` run verified
the DSL consumer through denial, grant, revocation and recovery. Denial
returned HTTP 500 with no Redis marker. Authorized requests returned 200
and wrote the expected marker. The local consumer stayed active throughout.
Other consumer types have unit coverage for this boundary.

## Resolution references

- res4-04 — fixed LinkSys references across namespaces without ReferenceGrant.
