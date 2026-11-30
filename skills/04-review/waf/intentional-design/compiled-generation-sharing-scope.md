---
name: compiled-generation-sharing-scope
description: Review WAF compilation ownership when routes or plugin resources share configuration.
knowledge_type: intentional-design
---

# WAF compilation follows the EdgionPlugins source

Routes that need the same WAF configuration can reference a dedicated
`EdgionPlugins` resource through rule-level `ExtensionRef`. In each Gateway
process, `resolve_route_ext_refs` looks up the published runtime. Adding a
route reference costs no additional WAF compilation. A route can separately
reference its application plugins so their updates leave the WAF source intact.
See [plugin composition](../../../../docs/en/user-guide/http-route/filters/plugin-composition.md).

For waf-06, the maintainer accepted the cost of configuring WAF separately
in multiple resources. The Controller copies the selected bundle contents
into each resource's `WafConfig.resolved_bundles` for sync. Each new
`PluginGeneration` starts with a fresh entry cache. When WAF is active,
`add_waf_with_cache` calls `WafPlugin::try_new` on a miss, so identical rule
sets can occupy multiple compiled allocations. Replacing a resource can
also repeat compilation after an unrelated entry changes.

This keeps the existing publication and validation boundary without a
process-wide content cache or a separate bundle distribution protocol.
The [publication guard](../regression-guards/named-profile-selection-and-bundle-publication.md)
describes same-source reuse, invalid updates, and in-flight ownership.
The closure relied on source inspection. Reconsider if deployments need many
independently configured WAF resources and measurements show material retained
memory, reload CPU, or sync traffic. Controller worker latency is tracked
separately in [ctrl3-01](../../../../tasks/improve-issues/ctrl3-01-controller-waf-trial-compiles-block-edgionplugins-worker.md).
