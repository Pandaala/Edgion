---
name: local-cache-readiness-deadline
description: Scope of the FileSystem and etcd processor readiness timeout.
knowledge_type: intentional-design
---

# Local cache readiness deadline

For FileSystem and etcd, `cache_ready_deadline_secs` bounds the wait for processor
registration and readiness. Once that wait succeeds, the generation may publish
ConfigSync after the configured interval. Operators observing service readiness
can therefore wait longer than the configured value.

`CenterBase::run_lifecycle_gated` awaits `wait_registry_ready`, calls
`run_post_cache_ready_revalidations` to enqueue work, registers the WatchObjs,
and then publishes the server. Enqueueing work does not wait for the workers to
finish processing it. A final clock check would discard completed preparation
without accelerating it. Expiry there would fail the first start or consume
recovery budget for a replacement facing the same inventory.

The operator accepted this publication delay for ctrl-recovery-06. The review
identified no permanently blocked queue. Revisit if measurements show the
post-cache work stalls, or if operators require a hard time limit on publication.
Kubernetes has its own lifecycle and deadline handling.
