---
name: edgion-gateway-config-global-aggregation-deterministic
description: Check EGC consumer scope, explicit process ownership, isolation and deletion.
knowledge_type: regression-guards
finding_id: res-03
---

# EGC consumer scope and isolation

## Contract

RES-03 replaces the full-store min/max and name-order selections. See the
[consumer scope spec](../../../01-architecture/02-gateway/egc-consumer-scope.md).
The historical types-misc-03 fix (2026-06-14) prevented map iteration order and
deletion from changing an aggregate unpredictably. Determinism remains required.
The prior aggregate could still reject another listener's webhook, change its
healthy backend selection or invalidate shared credentials.

## Evidence

In edgion-gateway, EdgionGatewayConfigHandler publishes the entire inventory.
ResolvedGatewayConfig resolves webhook limits, LB defaults and routed DNS per
generation. Listener handles retain their startup binding across updates and
deletion. Both Webhook callers use the captured session. The shared selector
keeps Service override absence distinct from zero. The process YAML owns
persistent LinkSys admission and selects one optional shared_defaults_egc.
Only its actual resource can supply inherited TLS proof and ExternalName
defaults. A missing selected object denies inherited TLS and resets shared
DNS. An unselected object cannot take its place.

Review full_set and partial_update together. Recheck startup before the first
EGC list, Secret-only rotation and deletion/recreation, request retries, L4
selection, mirrors and same-host DNS TTL separation. The listener is the
binding boundary. Classes sharing one physical listener must select the same EGC target.

## Verification

The gateway conf_handler_impl and selector unit tests exercise unrelated EGCs,
captured generations, deletion, explicit zero and owner choice. DNS cache tests
separate fallback TTLs. RES-03 local verification passed PluginPolicyDynamic
(two listeners and an unbound config), DnsResolutionFlap (shared owner and
Service precedence) and ExtProcTlsPolicyRecovery (inherited rejection and
recovery). The publication test
`shared_tls_changes_rebuild_inheriting_plugins_without_source_republication`
checks invalidation and recovery without source edits. These runs do not
establish Kubernetes deployment coverage or TLSRoute terminate support.
Re-evaluate if shared consumers acquire a new owner or listener retargeting changes.
