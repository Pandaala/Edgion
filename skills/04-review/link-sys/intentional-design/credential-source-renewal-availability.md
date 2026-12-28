---
name: credential-source-renewal-availability
description: Use when reviewing OAuth2 renewal ownership or serving managed credentials during Controller or conf_sync outages.
knowledge_type: intentional-design
---

# Controller-managed OAuth2 renewal and outage limits

## Conclusion and scope

Keep OAuth2 client credentials acquisition and rotation in the Controller for
LinkSys `type: credentialSource`. The maintainer accepts that a Gateway can
lose access to an otherwise healthy upstream if no replacement token arrives
before its current deadline. This decision covers both publication modes.
Static Secret references have no Controller-assigned token deadline.

## Rationale and evidence

Central acquisition keeps the bootstrap client secret out of the Gateway's
renewal path and lets consumers of a source share an issuer exchange. In
Kubernetes, `start_leader_jobs` starts the credential manager and
`acquire_and_publish` checks the Lease before contacting the issuer.
FS and etcd use the Controller's memory-only worker.

The Controller's `link_sys_material` reads the managed Secret or the
[active memory entry](../regression-guards/credential-source-single-active-memory.md)
and embeds the bearer value and `validUntil` in the consuming EdgionPlugins
`resolvedCredential`. Gateway `link_sys/runtime/store.rs` creates no client
for this source. A running Gateway can retain its applied configuration during
[leader handoff](../../../01-architecture/03-controller-gateway-link/kubernetes-leader-handoff.md),
but retaining the configuration cannot extend the token's validity.

The remaining service window depends on the installed deadline at disconnection.
For a fresh acquisition, `scheduler.rs` and `acquire_and_publish` reserve 30
seconds from the [token lifetime](../regression-guards/credential-source-token-lifetime.md)
measured from request start. The earlier of `rotation.interval` and half the
lifetime, with earlier-only jitter, schedules refresh. It gives no fixed outage
allowance. Even a successful refresh cannot help a disconnected Gateway until
the update reaches it.

At expiry, `CredentialInjector::run_request` rejects with HTTP 500. The upstream
request filter also checks deferred credentials before sending. On rebuild,
missing or expired material makes `CredentialInjector::create` return `None`
and `PluginRuntime::seal_fail_closed` blocks the affected plugin set.

## Alternatives and limits

Gateway renewal, including local fallback, would require granting issuer
access to replicas and could multiply token requests. Keeping centralized
renewal retains Controller publication and recovery complexity. A successor
can recover eligible unexpired generated Secrets. Process-local memory cannot
transfer to another leader, so it must reacquire. Neither mode guarantees
uninterrupted service or a particular recovery time.

## Verification and re-evaluation

All three Controller scheduler tests passed via `rustc --test`. Source review
covered the Gateway construction and runtime expiry tests and Controller
memory miss and expiry tests. No live outage or failover timing was measured.
Revisit if disconnected renewal becomes a requirement, observed recovery
delays exhaust the remaining lifetime, or issuer access policy changes.

## Resolution references

- `ctrl-svc-07` (P2, 2026-12-28). The maintainer accepted the availability
  tradeoff and declined a runtime change. See the
  [credential lifecycle](../../../../docs/en/user-guide/http-route/filters/edgion-plugins/credential-injector.md#credential-lifecycle).
