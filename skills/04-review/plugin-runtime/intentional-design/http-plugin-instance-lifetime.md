---
name: http-plugin-instance-lifetime
description: Review local HTTP plugin counters and outbound health when an EdgionPlugins source changes.
knowledge_type: intentional-design
---

# HTTP plugin instance state follows the source generation

## Conclusion and scope

For `gw-plugrt-02`, the maintainer accepted losing instance-local state when
the Gateway activates a replacement `EdgionPlugins` generation. Many plugin
changes are expected during planned releases. The Gateway does not enforce
release windows. Metadata or resolved dependency changes reaching the
publisher can also replace a generation.

## Rationale and evidence

On an update or full relist, `Inputs::set_http` in
`edgion-gateway/src/plugins/publication/publisher.rs` preserves the generation
for an identical source or a change only to the sync version. A fresh add or
a changed source creates a new `PluginGeneration` with an empty `EntryCache`.
The [publisher](../../../01-architecture/02-gateway/05-plugin-system.md#http-plugin-publication-specification)
constructs entries on demand. Allowed class views can share those instances.
Captured requests keep their old views, and [invalid DSL/WAF updates](edgionplugins-key-scoped-last-known-good.md)
can retain a previous executable under the existing guards.

Editing a sibling request header rule can therefore give the same key a fresh
[local quota window](../../rate-limit/intentional-design/local-fixed-window.md)
before the old one expires. Each `RateLimitLocal` initializes its own
`OnceLock<Rate>`. A rebuilt ForwardAuth client creates new
[`OutboundHealth`](../../link-sys/regression-guards/managed-outbound-per-destination-health.md)
and may retry a destination still cooling down in the old client. Dedicated
connection pools also start cold. The shared default HTTP pool can survive.

## Alternatives and limits

Keeping state with the instance avoids a process registry and cross-generation
invalidation rules. Reusing an entire entry by configuration alone could
carry stale outcome slots, resolved credentials or TLS bindings into a new
view. This decision covers HTTP instance state. External Redis counters,
Stream admission and independently published LinkSys providers have their
own lifetimes.

## Verification and re-evaluation

Source inspection established the sibling-edit path. Nine focused Gateway
tests passed, including `test_separate_plugin_instances`,
`rate_limit_local_is_lazy_shared_and_released_after_the_last_scope` and
`response_cache_http_plugin_watch_and_list_keep_generation_across_sync_versions`.
They did not exercise quota exhaustion across a sibling edit end to end.
Revisit if automatic updates frequently reset quotas, if a quota must span
releases, or if early retries or cold pools cause operational incidents.

## Resolution references

- `gw-plugrt-02` — accepted tradeoff on 2026-12-21. Runtime behavior unchanged.
