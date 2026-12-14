---
name: gateway-stream-plugins-same-namespace
description: Use when reviewing namespace boundaries for Gateway HTTP and stream plugin annotations and L4 route attachments.
status: fixed
finding_id: gateway-stream-plugins-same-namespace-reference
closed: 2026-08-03
knowledge_type: regression-guards
---

# Gateway and route plugin annotations are same-namespace

## Decision

`Gateway.metadata.annotations["edgion.io/edgion-stream-plugins"]` accepts only an unqualified
resource name. The Controller resolves it in the Gateway namespace. A slash-containing value makes
the Gateway-level `ResolvedRefs` condition false and is not entered into the StreamPlugins reverse
dependency index. The Gateway independently fail-closes the listener for such a value.

The former `namespace/name` behavior was not authorized by `ReferenceGrant`; existence validation
and reverse dependency tracking did not establish permission to consume another namespace's policy.

## Gateway HTTP and route stream attachments (res-01)

The original Gateway stream correction left two other paths open. A Gateway
could attach another namespace's EdgionPlugins, including a CredentialInjector
that could send an injected credential to the Gateway owner's upstream. L4
routes could execute foreign stream policy. The HTTP credential consequence
does not follow from stream attachment alone.

The [attachment contract](../../../01-architecture/02-gateway/05-plugin-system.md#plugin-attachment-namespace-contract)
requires local targets, including when another owner already made a foreign
source available. `HttpPluginAttachments::Gateway` checks the normalized
namespace before lookup. Gateway registration omits the invalid edge and
status reports an unresolved reference. Publication preserves the rejecting
slot through `http_attachment_keys`. `StreamPluginAttachment::key` rejects
foreign TCPRoute, TLSRoute and UDPRoute keys before both route publication
and route-unit construction. Their configured error projects to an empty
key and denies traffic. Both paths retain explicitly local qualified names.
Cluster-scoped EGC global references keep their separate authority.

For TCPRoute, TLSRoute and UDPRoute, `route_utils::stream_plugin_ref_error`
projects the same `InvalidRouteTarget` into each owned parent's `ResolvedRefs`
condition. Previously a foreign key denied admission while status could stay
true. Keep the implementation-specific `InvalidStreamPluginsRef` reason below
standard backend errors and leave `Accepted` alone. Re-evaluate the annotation
on every status update, including metadata-only changes. This check makes no
claim about local plugin existence. Adding one would require dependency tracking
and requeue on target changes.

The Controller tests passed for two parents at an unchanged generation and
for backend reason priority in either input order. Local PluginPolicyDynamic
verified that TCPRoute, UDPRoute and passthrough TLSRoute kept `Accepted=True`
while `ResolvedRefs` changed from true to false and back with traffic admission.

## Sharing model

Operators who need common data across multiple Gateway namespaces should keep a local
`EdgionStreamPlugins` wrapper in each namespace and reference shared `EdgionConfigData`. That path
already enforces `ReferenceGrant` and target `visibility`, while leaving plugin composition and
failure behavior under the Gateway namespace's control.

Reintroducing shared cross-namespace executable policies requires a separate design: target-side
authorization, grant-change revalidation, an authorization result transported to the data plane,
and a Gateway-side fail-close check that cannot be bypassed by supplying `namespace/name` directly.

## Resolution references

- `gateway-stream-plugins-same-namespace-reference` — 2026-08-03.
- `res-01` fixed the Gateway HTTP and route stream paths. Targeted
  `plugin_attachment_fields` tests passed for all four owners and EGC.
  Gateway publication tests passed for a foreign target already active as
  a class global, local namesakes, rejected stream demand, pinned snapshots
  and recovery. Controller Gateway handler tests, AccessLogExtern and local
  PluginPolicyDynamic passed. The dynamic test verified Gateway status, HTTP
  500 with zero upstream attempts, TCP, new UDP sessions and TLS passthrough
  through local, foreign and restored local references. TLS termination was
  skipped by the existing capability gate. Kubernetes was not exercised.
  Recheck both publication and runtime admission when introducing
  a new attachment owner, changing key normalization or allowing shared execution.

## Actual stream attachment owner boundary (C2)

Controller Gateway registration/status now bind the actual owner before any EdgionStreamPlugins read. Invalid owner/slash references register no edge. Gateway publication preserves configured-invalid denial and excludes the empty sentinel before source lookup, including executable empty-key decoys and shared listeners. No Grant policy changes. See the [canonical stream attachment contract](../../plugin-runtime/intentional-design/stream-plugin-store-key-normalization.md).
