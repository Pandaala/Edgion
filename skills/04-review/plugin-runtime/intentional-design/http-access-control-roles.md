---
name: http-access-control-roles
description: Review reuse across IP lists, general request conditions and administrator-managed access profiles.
knowledge_type: intentional-design
---

# HTTP access-control roles and shared matching

## Conclusion and scope

The product decision for `gw-plugin2-04` keeps three `EdgionPlugins.spec.requestPlugins`
entries available. Review the shared mechanisms separately from the policies that
consume them.

| Plugin | Intended use | Decision |
|---|---|---|
| `IpRestriction` | IP allow and deny lists | Check deny first. Nonempty `allowRefs` require a match. Otherwise use `defaultAction` after a deny miss. |
| `RequestRestriction` | General request attributes and identities | Required `mode` determines whether a matching `conditions` expression allows or denies. |
| `RequestAccessPolicy` | Administrator-managed profiles and imported URL rules | Select a profile and require a match in every `requiredRuleGroups` group. Each group accepts any one of its `anyOfRules`. |

Administrator management describes intended use. The request filter evaluates
traffic and does not establish who may author the resource. Verify configuration
permissions separately before relying on an administrator-only deployment.

## Rationale and evidence

The [project rules](../../../../AGENTS.md#cross-cutting-unification-rules)
specify allow and deny lists with `defaultAction` in rule 11. Only the IP plugin
exposes that shape directly. This decision accepts the two existing specialized
interfaces and their different fallback semantics. It does not change rule 11
for new designs or authorize separate predicate implementations.

- `IpConditionCompiler::new` binds the owning fields to shared IpList data.
  `bind_acl` supplies [the IP ACL evaluator](../../ip-restriction/regression-guards/deny-allow-default-algorithm-extracted-to-evaluate-ip-access.md).
  `bind` supplies IP predicates for conditions and primary profile rules.
  Preserve the distinction between `DirectPeerIp` and `RemoteIp`.
- `RequestRestriction::with_ip` and the profile compiler use the same
  [ConditionSet](../../plugin-metadata/mandatory-design/condition-set-single-owner.md)
  compiler and `CompiledConditionSet::evaluate_async`. Keep the
  [consumer-specific handling of missing references](../../plugin-metadata/regression-guards/unresolved-condition-references-need-consumer-policy.md).
  A required Deny dependency can stop dispatch with 500 while an unavailable
  Allow alternative can leave a usable sibling.
- `RuntimeUrlIndex` uses `edgion_algo::matcher::radix_path`. It retains all
  matching candidates for host and supplemental checks across groups. A single
  winning route cannot substitute for that result. A negated path `keyMatch`
  can express a simple exclusion on an inline candidate, without providing a
  profile-wide deny list.
- All three validate [final HTTP statuses](../../resources/regression-guards/request-local-reply-final-status-validation.md).
  The first two prepare JSON message bodies at construction and share
  `send_gateway_plain_error_response`. The profile plugin returns `ErrResponse`
  with message bytes. The remaining JSON formatting overlap is small and cold.

## Alternatives and limits

Combining all three into one list model would require explicit replacements
for selector updates, scoped URL imports and required-group composition.
Keeping them separate costs operators three fallback conventions. When several
enabled filters would reject, the first terminal result determines the reply
in `PluginRuntime::run_request_plugins_impl` and the request arm of
`ExtensionRef` dispatch. Internal filter failure branches alone cannot predict
the response to malformed configuration because validation can seal the runtime
before dispatch.

## Verification and re-evaluation

Source and unit-test assertions reviewed for deny precedence, missing IP,
unresolved Deny versus Allow alternatives, required groups, imported URL
ownership and invalid selector handling. No live deployment or workload study
was performed. Revisit shared code when equivalent mechanisms diverge or need
parallel fixes. Revisit [single-mode policy](../../request-restriction/regression-guards/mode-is-required-no-default-polarity.md)
when repeated mixed policies cannot be expressed adequately with conditions or
chaining. The presence of a profile plugin alone does not meet that threshold.

## Resolution references

- `gw-plugin2-04` (P3, 2026-12-21) — separate roles retained by user decision.
