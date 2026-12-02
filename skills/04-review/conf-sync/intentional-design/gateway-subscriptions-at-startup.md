---
name: gateway-subscriptions-at-startup
description: Review changes to Controller advertisements and Gateway subscription lifetime.
knowledge_type: intentional-design
---

# Gateway resource subscriptions are selected at startup

Treat changes to `conf_sync.no_sync_kinds` as a coordinated restart operation.
Configure all serving Controllers with the desired set and restart them before
restarting the affected Gateways. Ordinary resource updates within subscribed
kinds continue through List and Watch.

The Controller filters its Watch objects in `ProcessorRegistry::all_watch_objs`.
Gateway startup passes `ServerInfoResponse.supported_kinds` to
`start_watch_kinds`, which includes the required Gateway kinds, sets readiness
requirements and starts workers for locally cached kinds. Runtime connection
recovery leaves the startup subscription set in place.

For `conf-sync-03-reconcile-advertised-kinds`, the maintainer accepted the
restart cost to avoid adding live worker creation, retirement and cache
invalidation. A running Gateway can miss newly advertised optional kinds or
retain previously published routes for removed kinds. Restarting only the
Controller or failing over between differently configured replicas can expose
this interval. A temporary disconnect supplies no authority to discard routes.

The startup and recovery paths were checked by source inspection. Revisit
this decision if uninterrupted changes to the advertised set or transparent
failover between replicas with different kind sets become a requirement.
