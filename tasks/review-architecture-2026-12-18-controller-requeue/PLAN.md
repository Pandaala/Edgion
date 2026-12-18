# Controller dependency and requeue review

Baseline f7025a31e. Scope is the Controller notification mechanism, across configuration centers and through publication. Other workspace sources are supporting evidence only.

1. Trace entry points, queue and worker semantics, publication and cleanup. Inventory direct calls and indirect triggers separately.
2. Read-only partitions in parallel. A covers dispatch and lifecycle outside resource_processor plus processor, context and ref_grant. B covers Gateway, Route, delegation, attachments and policies. C covers remaining reference managers, secret material, plugins, configuration and service notifications. Coordinator checks joins, negative cases and observability.
3. Challenge claims against original sources across partitions. Check Gateway API status, allowed references, ordering, loop limits, confidentiality and cost. Separate present defects from potential regressions.
4. Independently review the resulting design, resolve contradictions, check drift and publish bounded proposals with acceptance criteria. No runtime edits or task closure.
