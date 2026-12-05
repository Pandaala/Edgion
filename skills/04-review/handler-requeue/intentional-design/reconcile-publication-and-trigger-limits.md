---
name: reconcile-publication-and-trigger-limits
description: Use when assessing unchanged runtime publications or a lost Gateway status notification at a trigger-chain limit.
knowledge_type: intentional-design
---

# Publication on reconcile and notification loss at the trigger limit

The disposition of `ctrl-proc-02` is to keep the current behavior and accept the following costs.

- A publishable runtime reconcile calls `ResourceProcessor::save` even when its output equals the previous publication. `ServerCache::push_event` assigns a version and wakes watchers. This consumes Watch history on each such reconcile. No measurement established frequent relists or material sync cost. A transport comparison alone cannot establish which handler side effects are safe to skip. See the [ACME notification contract](../../acme/regression-guards/resource-change-notification-gating.md).
- When an HTTPRoute moves between Gateways, the attachment tracker and parent index record the change before `HandlerContext::requeue_changed_gateways` dispatches the affected keys. At the depth or cycle limit, `HandlerContext::requeue` logs and drops the notification. An identical Route reconcile can see an empty delta. The former parent's `status.listeners[].attachedRoutes` may therefore stay stale until that Gateway reconciles again. Eventual correction without a further trigger is unproven. Retaining the [cascade limit](../../../01-architecture/01-controller/06-requeue-mechanism.md) bounds cyclic work.

The assessment used source inspection. No live event sequence reproduced a stale Gateway count. Reopen the publication decision if unchanged updates measurably drive Watch expiry or sync load. Reopen the delivery decision if a real event sequence reaches a limit and leaves stale status after queues drain, or if recovery without another event becomes mandatory.
