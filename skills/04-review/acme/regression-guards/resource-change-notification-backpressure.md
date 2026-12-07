---
name: resource-change-notification-backpressure
description: Historical review evidence for ACME; revalidate against current code before applying.
knowledge_type: regression-guards
---

# Resource change notification backpressure

## Recorded conclusion

On 2026-06-14 the service replaced `try_send` with an awaited send to preserve
notifications when the ACME command channel fills. A May review had recorded
the change before it landed. The admin trigger reports HTTP 503 if its command
cannot be enqueued.

## Evidence boundary

Controller workqueue notification sends have since become [capacity-independent](../../controller/regression-guards/workqueue-producer-progress.md). The ACME service handles notifications on a separate channel.

The handler sends `ResourceChanged` from `after_publish` when its comparison
with the previous processed cache requests a notification, and on delete.
The startup scan and admin trigger send their own command variants. The worker
merges pending triggers for a busy key and polls checks and issuance jobs
through its `FuturesUnordered`. A sender waiting for capacity holds no service
lock and has no send deadline. See the [notification guard](resource-change-notification-gating.md).

This decision was migrated from an earlier review record. The historical source paths,
verification claims, and assumptions describe that resolution, not a new code audit.
Before applying it to a new finding, trace the current implementation and tests.
Re-evaluate if the cited mechanism, dependency, or threat model changes.

## Resolution references

- `controller-03` — 2026-06-14.
