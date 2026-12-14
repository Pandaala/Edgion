---
name: stream-plugin-store-key-normalization
description: Use when reviewing local stream plugin attachments and owner-specific qualification rules.
knowledge_type: intentional-design
---

# Stream plugin key normalization depends on the attachment owner

## Conclusion

`PluginPublisher` source and attachment inputs use fully-qualified `namespace/name` strings, but
the operator-facing annotation contract is intentionally different at the two attachment layers:

| Site | Accepted annotation value | Normalization |
|------|---------------------------|---------------|
| `Gateway` listener connection filter | unqualified `name` only | expand with the Gateway namespace |
| `TCPRoute` / `TLSRoute` / `UDPRoute` | `name` or local `namespace/name` | expand a bare name with the route namespace and require an exact namespace match for qualified values |

Gateway-level attachments are same-namespace because the previous qualified-name path loaded an
`EdgionStreamPlugins` from another namespace without `ReferenceGrant` authorization. The Controller
now reports a slash-containing Gateway value as unresolved and does not register the dependency.
`GatewayInput` independently maps such a value to an impossible publication key, preserving
fail-close if configuration bypasses Controller validation.

The later [res-01 decision](../../security/regression-guards/gateway-stream-plugins-same-namespace.md)
also restricts route attachments to local policies. Keeping explicit local keys lets
operators spell the full key. Sharing a bundle across namespaces now requires
separate local definitions. Gateway and route grammars still differ.

## Reuse without sharing the executable policy

Separate same-namespace `EdgionStreamPlugins` resources may still reuse central lists and selectors
through `EdgionConfigData`. Cross-namespace `EdgionStreamPlugins` → `EdgionConfigData` references
already have explicit `ReferenceGrant` and target `visibility` enforcement. This separates local
ownership of plugin composition and failure behavior from shared ownership of policy data.

## Review rules

- Do not restore qualified Gateway references without a complete design that transports an explicit
  authorization result to the Gateway and retains independent fail-close enforcement.
- Keep explicitly local qualified keys valid on TCPRoute, TLSRoute and UDPRoute.
- A new stream attachment consumer must document which namespace owns the attachment and normalize
  to the publisher's `namespace/name` key accordingly. `StreamPluginStore` is now a conf-sync source
  adapter, not a data-plane lookup boundary.

## History

F-004 (2026-05-26) fixed bare-name expansion at the Gateway listener. The later
`gateway-stream-plugins-same-namespace-reference` finding retained that expansion but removed the
unrestricted qualified-name branch.

## Actual stream attachment owner boundary (C2)

The finite `StreamPluginAttachment` facade validates a configured actual owner before
projecting its key. Omitted owner namespace defaults to `default`; explicit empty or
invalid namespace and missing/invalid owner name cannot yield a key. Absent/blank
annotations remain absent even on malformed owners. Preserve raw dependency owner
metadata and existing Gateway clear-before-add/recovery behavior.

Gateway rejects any slash. L4 previously preserved any slash-containing value.
The actual route adapter now rejects a foreign prefix, empty suffix or extra slash.
It still trims the annotation, prefixes bare values and adds no target DNS-label
rules. ReferenceGrant does not extend the allowed namespace.

Configured invalid fields retain the existing empty-key runtime sentinel, distinct
from absence. Publisher cold demand excludes it before source/ID reads, and Gateway
connection publication returns Unavailable before raw lookup. Even an executable
empty-key raw inventory entry cannot satisfy it. Existing TCP/UDP and TLS missing-view
denial, stage selection, policy handling and captured-view lifetimes remain unchanged.

RouteInput retains the configured-invalid sentinel, but all three route-unit constructors already reject malformed owners through their backend-reference identity gate before stream projection. An absent annotation does not bypass that independent gate.
