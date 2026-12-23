---
name: compiled-generation-sharing-scope
description: Review Controller WAF trials on reconcile and Gateway generation sharing across routes.
knowledge_type: intentional-design
---

# WAF compilation follows the EdgionPlugins source

## Gateway generation sharing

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
memory, reload CPU, or sync traffic.

## Controller compilation on reconcile

For ctrl3-01, the maintainer accepted repeated strict compilation on the
serial EdgionPlugins worker given the expected low frequency of configuration
updates. A dependency can requeue an unchanged resource. For example,
`notify_consumers` can requeue a current CredentialInjector consumer after
an in-memory token publication. Keeping WAF on a dedicated resource isolates
it from updates to separately configured credentials.

In the [Controller handler](../../../../edgion-controller/src/conf_mgr/sync_runtime/resource_processor/handlers/edgion_plugins.rs),
`parse` calls `resolve_waf_bundles` for each reconcile. For each profile with
resolved required inputs, it tries the required set and, on success, each
available optional addition in order. Across profiles the limit is 64 trials.
After successful selection, `update_status` calls `WafConfig::validation_error`,
which compiles the selected set again. The [shipped policy](../../../../config/waf/crs-4.25.1-supported-v1/generated/EdgionConfigData_crs-supported-policy.yaml)
has two profiles with only required bundles, giving three compiler calls on
a successful reconcile with both profiles valid.

This keeps validation local to each snapshot and avoids maintaining a verdict
cache across changes to bundle order and contents, rule selection, compiler
budgets and body inspection mode. The numeric `controller_selection_summary`
alone cannot certify success. Checking only the desired and default profiles
would lose diagnostics for inactive profiles.

Source inspection confirmed the call counts. No queue latency or CPU time
was measured. Compilation occupies a Tokio thread and delays later items of
the same kind. Revisit reuse of the successful trial for status or a bounded
verdict cache if profiling attributes material CPU or queue delay to repeated
trials, especially during credential rotation or shared policy updates.
Preserve current reference authorization and independent Gateway validation.
The [workqueue rules](../../../00-design-rules.md#h-controller-workqueue-discipline-controller-conf_sync-only)
still apply. This decision covers only the bounded compilation work.
