# Controller workqueue alert coverage and stage diagnostics

Track both observability changes on the remote workqueue implementation.

1. Cover ready FileSystem controllers in the sustained backlog warning. Preserve the same-target readiness and leadership gates for election-backed deployments, the distinct-key threshold above 1000 and the two-minute interval.
2. Export the ready and delayed key counts by kind for diagnosis. A key present in both stages contributes to each stage once and to the alert backlog once. Sample in constant time and clear retired series on a registry reset.

Acceptance includes queue membership transitions, scrape sampling after replacement, catalog validation, and rule tests for FileSystem, standby, initialization and threshold duration.
