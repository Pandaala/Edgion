---
name: plugin-runtime-god-match
description: Decide on "god object / huge file / should use registry / should use enum_dispatch / should split files by stage" findings about the central match dispatch in plugin_runtime.rs. Audited design tradeoff, will not fix.
knowledge_type: intentional-design
---

# plugin_runtime.rs Central Match Dispatch — Audited Design Tradeoff

**Audit date**: 2026-04-26
**Linked issue**: P2-06 (closed, not fixed)
**Conclusion**: **The current central match dispatch is deliberately retained; "god object / should use registry / should use enum_dispatch / should split files by stage" fix suggestions are not accepted.**

## Construction and diagnostics

### 1. Keep the four stage factories exhaustive

In `edgion-gateway/src/plugins/runtime/plugin_runtime.rs`, each new variant must be
classified by all four `create_*_from_edgion` matches. This keeps ordinary stage
construction visible in one place and makes an omitted arm a compiler error.
The stage builders own indexed errors and invalid-runtime handling.

Resources owns diagnostic names through `EdgionPlugin::type_name()`. Gateway
diagnostics use that accessor directly. `policy_type_name()` has a distinct purpose
because an `InvalidConfig` marker can retain the known plugin name for policy lookup.
Gateway `plugin_validation_error()` delegates to shared validation with specific
handling for RegionRoute structural checks and the resolved CSRF signing key.

### 2. Avoid distributing construction across per-plugin trait implementations

Default trait methods returning `WrongStage` could hide a missing classification.
Runtime registration would lose compile-time exhaustiveness. Switching factory
dispatch to `enum_dispatch` would only affect configuration construction.
Requests already execute shared filter chains through `Arc<dyn RequestFilter>`
and the corresponding response traits.

### 3. Keep the stage overview together

Splitting the four matches into separate files leaves the same registration
work and makes the stage choices harder to compare.

## When to Re-Evaluate

Revisit when at least five HTTP plugins are added in three months, a new stage
or hook requires a rewrite, or contributors repeatedly make registration errors.

Seven HTTP plugins were added between October 7 and 13, 2026. Reassessment
confirmed that a single declaration could save three edits in the same file
for an ordinary request plugin. Defer macro generation because direct factory
results alone cannot describe stage eligibility. For example, Wasm, ExtProc
and Guardrail can be installed by request builders before ordinary dispatch,
where their direct request arms return `WrongStage`. Any future prototype must
keep exhaustive matches, preserve those construction paths, and verify placement
against Resources `applicable_stages_by_name`.

## Related: `PluginRuntime` deliberately does NOT implement `Clone` (g2-011 fix)

**Audit date**: 2026-05-15
**Linked issue**: g2-011 (closed, fixed)

If a finding suggests `PluginRuntime` should `#[derive(Clone)]` or "implement Clone properly," **close it**. The previous empty `impl Clone` (`fn clone(&self) -> Self { Self::new() }`) was a footgun: any misuse like `runtime_arc.as_ref().clone()` would silently strip the entire plugin chain from the request path with no compile-time or runtime signal. It was removed; sharing is done exclusively via `Arc<PluginRuntime>`, and Gateway rebuilds use scoped route `from_*` constructors or `compile_plugins()` with `new()` and the stage builders at configuration publication.

A real `Clone` impl is also not feasible without forcing a `Clone` bound onto every `dyn RequestFilter` / `dyn UpstreamResponse*` trait object in the four stage `Vec`s — an unwanted constraint on every plugin implementation.

The stream types have a different representation: both hold ordered
`Vec<Arc<dyn ...>>` plugin chains. `StreamPluginRuntime` derives `Clone`, which
copies the vector and increments each plugin Arc; it preserves the chain and
shares plugin state, without deep-cloning plugins. This is O(number of plugins),
not an O(1) clone of the entire vector. `TlsRoutePluginRuntime` currently has no
`Clone` implementation despite also using Arc-backed entries. `StreamPluginStore`
forwards source facts to `PluginPublisher`, which atomically publishes outer Arcs
constructed through the source-bound `StreamPluginGeneration`. Do not infer a
blanket no-clone rule for stream runtimes or confuse a chain-preserving Arc clone
with the removed empty-runtime clone.

Source inspection for `correct-plugin-runtime-architecture-documentation`
confirmed the constructor and sharing boundaries in `plugin_runtime.rs`, HTTP/gRPC
`match_unit.rs`, `plugins/http/{conf_handler_impl,plugin_store}.rs`, request
reference resolvers/caches, and both stream runtime implementations. The Controller
validates the schema; executable runtime construction and immutable publication
belong to the Gateway. This documentation correction changes no runtime behavior
and requires no new integration-test issue.

## Resolution references

- `P3-g4-006` — —.
- `g2-011` — —.
