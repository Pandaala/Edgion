---
name: inbound-proxy-trust-reference-status-reasons
description: Use when reviewing Gateway and listener ResolvedRefs for an inbound PROXY trust reference.
knowledge_type: regression-guards
---

# Inbound PROXY trust reference status reasons

## Conclusion and scope

A Gateway can reference `ProxyProtocolTrust` EdgionConfigData through
`edgion.io/inbound-proxy-protocol`. When this is the only reference failure,
the Gateway and selected listeners report the same `ResolvedRefs` outcome.

| Resolution outcome | Status / Reason |
|---|---|
| Existing cross-namespace `visibility: Namespace` target with reference validation enabled and no matching ReferenceGrant | `False` / `RefNotPermitted` |
| Missing target | `False` / `InvalidProxyProtocolRef` |

## Rationale and evidence

In [the Gateway handler](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/gateway.rs),
`resolve_inbound_proxy_protocol_with_lookup` looks up the target before evaluating
the [EdgionConfigData grant policy](../../../01-architecture/05-resources/15-edgion-config-data.md#actual-inbound-proxy-reference-field-c3).
It records `ReferenceNotFound` or `ReferenceNotPermitted` in the `code` field of
`GatewaySpec.resolved_inbound_proxy_protocol`'s `Invalid` variant. `update_status`
uses that code for the Gateway condition and passes it to `update_listener_conditions`
for the listener names recorded in the variant. Both map denial to `RefNotPermitted`
and a missing target to `InvalidProxyProtocolRef`.

The Gateway condition can report a different reason when another reference error
takes precedence, including a backend client-certificate failure. On a selected
listener, its TLS reference errors can also take precedence. Unselected listeners
receive no PROXY reference error from this policy.

## Verification and re-evaluation

The English and Simplified Chinese ReferenceGrant examples were checked against
both Controller reason branches. The [Controller unit tests](../../../../edgion-controller/tests/unit/conf_mgr/sync_runtime/resource_processor/handlers/gateway_test.rs)
cover the typed denial and missing-target outcomes in
`actual_proxy_typed_grant_visibility_and_target_failure_order_are_preserved` and
the missing-target status at both levels in `proxy_protocol_reference_error_merges_exact_conditions`.
Both tests passed in targeted `cargo test -p edgion-controller --lib` runs.
The [lifecycle script](../../../../edgion-tests/integration/scripts/integration/test_proxy_protocol_policy_lifecycle.sh)
was inspected for its separate Gateway-level expectations for `denied` and `missing`.
Recheck both guides if the lookup order, reason mapping, or merged reason precedence changes.

## Resolution references

- `07-correct-grant-denial-reason` (`gw-core3-01` follow-up), docs-only correction of the selected listener reason.
