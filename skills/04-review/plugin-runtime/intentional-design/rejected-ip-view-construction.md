---
name: rejected-ip-view-construction
description: Review repeated construction and outbound work when an HTTP class view fails IP compilation.
knowledge_type: intentional-design
---

# Constructor side effects in rejected IP views

## Conclusion and scope

For `gw-plugin-02 follow-up 1`, the user accepted the cost of repeated
construction on 2026-12-15. Keep the [failed IP binding guard](../regression-guards/scoped-policy-runtime-publication.md#failed-ip-binding-in-one-class-view)
across all four HTTP stages. Existing valid slots remain reusable. On a miss,
a rejected view can build its own instance even for an IP-independent plugin.

## Rationale and evidence

`PluginRuntime::add_resource_filters_with_cache` continues collecting diagnostics.
`seal_fail_closed` prepends a rejection gate, and the publisher retains the
filters in each class scope. If a rejected view compiles first, a later valid
view can build another instance. Reversing the order can avoid that duplication.

With active health checks enabled, each ForwardAuth client can run periodic
probes until the client drops (`http/common/outbound/client.rs`). Each valid
OpenidConnect instance can also start discovery prewarming with bounded retries
(`http/openid_connect/plugin.rs`). These costs can outlast compilation.

## Alternatives and limits

Classifying reusable entries by plugin name could miss IP conditions on
otherwise independent plugins. Stopping at the first error loses diagnostics.
The accepted cost applies to rejected views only. Valid views must continue
to share correctly bound entries.

## Verification and re-evaluation

Source inspection established these task lifetimes. The authentication regression
tests verify isolation and valid reuse, without measuring outbound task counts.
Revisit if rejected scopes generate material probe traffic, constructor side
effects grow, or background activation moves to publication.
