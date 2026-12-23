# EGC consumer scope (RES-03)

## Contract

Accept every delivered EdgionGatewayConfig (EGC). Publication prepares each named
generation independently. Only a binding grants that generation an effect.
Physical listeners keep the startup GatewayClass parametersRef handle. Different
classes needing different defaults use distinct sockets. A port number alone
is not a binding. Startup checks co-owners against the same config handle.
The plugin publisher retains each selected listener's target through Gateway
and GatewayClass updates. If an admitted owner selects a different target,
publication withholds that listener's entire index and connection view to
prevent fallback to a wildcard peer. Restoring the target restores eligibility.
Selecting a new target for the physical service requires a process restart.

HTTP and gRPC forwarded origin trust is request-scoped. Compile
`forwardedHeaders.trustedIpRefs` into the class's immutable `PluginScope`.
After matching, use the selected Gateway's captured scope for all three
origin headers. Never borrow the physical listener's EGC for this decision.
Global RealIp and XFF limits remain listener defaults.

## Implementation order

1. Webhook calls and key resolution use the request's existing immutable EGC.
   Enforce the smaller of its limit (default 16384 bytes) and the prepared
   client's limit while streaming. A local overflow cannot eject the endpoint.
2. Share Service membership, health, ejection state and selectors. Keep the
   optional Service override distinct from the EGC default (0). Explicit zero
   wins. HTTP/gRPC retain both policy generations across retries. L4 and mirrors
   use the live Service override and the calling connection/session/request EGC.
3. Resolve request-scoped external hostnames with the captured EGC, retaining
   Gateway overrides and live LinkSys lookup. Do not pool answers across
   incompatible resolver identities. ExternalName endpoint membership and mode
   must agree with the background table for each Service.
4. Move persistent LinkSys admission to gateway.link_sys_max_instances_per_kind
   in process YAML (1..10000, default 200). Keep provider exclusions and updates.
5. A shared client has one connection identity. Local TLS overrides retain
   precedence. Only gateway.shared_defaults_egc in process YAML can select an
   EGC for inherited outbound TLS and shared ExternalName DNS. No selector
   means built-in defaults. A configured but missing owner must fail closed
   for inherited TLS. Keep Controller proof, Secret rotation, client revocation
   and redaction. Never choose a replacement by resource order.
6. Use the same explicit owner for background DNS and its corresponding
   ExternalName consumers. Preserve Service overrides, refresh and cache bounds.
   Owner deletion restores built-in DNS policy. Changing a process setting
   takes a restart. Updating the selected EGC uses normal dynamic publication.

## TLS publication

A change to effective shared TLS defaults invalidates inheriting request plugin
slots in current and retained generations, including when no plugin source
changed. Preserve plaintext and fully local slots. An inheriting inline
ExternalAuth also triggers the existing HTTPRoute rebuild, including delegated
children. That rebuild may recreate other inline clients as on a route relist.
Take the HTTP rebuild lock before the publisher writer gate. Switch defaults
and prepare the new tables inside that gate, then commit them with the class
policy and plugin entries in one publication. New parent rules use a separate
delegation graph. Captured listeners keep their previous graph and policy.
Persistent LinkSys runners withdraw the old generation synchronously on a
forced post and drain it asynchronously. This does not cancel borrowed clients.

## Verification

Exercise two listeners with distinct EGCs, an unrelated third config, shared
targets and policy overrides. Verify add/update/remove, old and new generations,
explicit zero, missing owner, TLS recovery, DNS precedence and admission limits.
Keep the existing single integration topology. No new request-time lookup,
credential copy, per-class pool or per-class health table is required.
