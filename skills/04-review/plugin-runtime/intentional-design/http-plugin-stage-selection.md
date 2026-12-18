---
name: http-plugin-stage-selection
description: Use when reviewing EdgionPlugins stage keys, ordering and request-owned response callbacks.
knowledge_type: intentional-design
---

# HTTP plugin stage selection and ordering

## Conclusion and scope

The accepted RES-05 design keeps four independently ordered arrays. Operators choose
`requestPlugins`, `responseHeaderPlugins`, `asyncResponsePlugins` or
`responseBodyPlugins` according to the [stage table](../../../02-features/03-resources/13-edgion-plugins.md#plugin-execution-stages).
The three response names describe configuration fields. Keep diagnostic stage
identifiers and internal callback names separate from serialized field paths.

## Rationale and evidence

`HTTP_PLUGIN_STAGE_EXCEPTIONS` in `edgion-resources/src/resources/edgion_plugins/validate.rs`
places ResponseRewrite in synchronous headers and BandwidthLimit in streaming body
processing. Independent request and [async response DSL](../../concurrency/regression-guards/dsl-response-stage-async-no-block-in-place.md)
entries can share request context. A [response-only Wasm binding](../../wasm/regression-guards/request-execution-lifecycle.md)
remains request-owned to retain one stream context. Preserve the
[async body admission rule](../../resources/regression-guards/async-response-body-admission.md).
Gateway `PluginRuntime` walks each chain in registration order.

## Alternatives and limits

A single list with automatic response reversal would couple independent orders
and require extra ordering controls to recover them. Explicit stages retain a
placement learning cost and separate validation and construction paths. This
choice does not require duplicate internal implementations. A plugin with
stream-local state may need a request-owned companion.

## Verification and re-evaluation

Check `EdgionPluginsSpec` output and schema against `EdgionPluginsSpecShadow`
input, the structural CRD, strict ingest and Gateway compilation. A mismatch can
silently lose an array. Test indexed errors and the unchanged stage values from
`first_nested_ext_ref_stage`. Follow the [migration guide](../../../../docs/en/migrations/response-plugin-keys.md)
to verify the persisted arrays and effective Gateway configuration in both directions.

On 2026-12-18 the schema and strict-ingest tests, Controller diagnostic tests,
Gateway indexed-path and exact delay tests, and local ResponseCacheDynamic
passed. The dynamic case checks seven publications with header and script
markers and both peers' array contents. A disposable Kubernetes cluster retained
all three arrays through migration and rollback and enforced the async body CEL
rule. The first Kubernetes dynamic run stopped before the seven transitions.
After [correcting the cache fixtures and replica checks](../../http-body/regression-guards/bounded-response-cache-capture.md#dynamic-origin-counts-across-replicas),
ResponseCacheDynamic also passed on three Kubernetes replicas with compression
enabled. Each publication checked the Controller and Gateway arrays, matching
publication metadata and the uncached header and DSL markers. The body rate
was checked in configuration, without inferring throughput from these probes.

Revisit when a new phase, cross-stage state lifetime or ordering requirement
cannot be expressed by the current model.

## Resolution references

- RES-05 (res-05), 2026-12-18. The user accepted explicit stages with renamed
  response fields after considering a single ordered list.
