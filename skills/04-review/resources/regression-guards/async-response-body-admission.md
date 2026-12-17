---
name: async-response-body-admission
description: Use when changing EdgionPlugins async response entry admission or body conditions.
knowledge_type: regression-guards
---

# Async response plugin body admission

## Conclusion and scope

The EdgionPlugins CRD rejects a present body object on an enabled
`spec.upstreamResponsePlugins[]` entry, including when `enable` defaults to true.
A disabled entry can retain a structurally valid block. Remove it before enabling.
Keep the property declared under the
[schema contract](../../../01-architecture/05-resources/00-schema-transport-contract.md)
so pruning cannot hide the input from the item-level CEL rule.

## Rationale and evidence

Sharing the request body schema previously admitted an option with no async
response consumer. Raw decoding still preserves `UpstreamResponseEntry.body`.
For otherwise valid enabled DSL, `validate.rs::validate_body_entries!` and
`PluginRuntime::add_from_upstream_responses_with_cache` report the unsupported
block. That diagnostic alone does not prevent script execution.
`EdgionPlugin::accepts_body` returns false for response DSL, so
`resolve_body_requirement` installs no gate. The condition walkers in
`refs/condition_fields.rs` and the preparse passes still see raw body conditions.
Invalid conditions can yield separate errors.

## Alternatives and limits

Removing the property would allow silent pruning. Keep request gates,
[late request reads](../../http-body/mandatory-design/explicit-request-body-prebuffer-for-late-read.md)
and streamed response chunks independent of this admission check.

## Verification and re-evaluation

The CRD coverage suite passed, including `async_response_body_admission`.
Kubernetes v1.37.0 server dry runs accepted default and explicit enabled DSL
without body, rejected both with body, and retained a disabled entry's size
limit. Check raw input separately with `async_response_body_raw_dsl_diagnostics`.
Revisit when stage capabilities, defaults, condition traversal or pruning change.

## Resolution references

- res-04 (`resolve-async-response-body-field`) fixed the admission gap.
