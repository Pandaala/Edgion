---
name: endpoint-slice-port-scans
description: Why Service discovery scans EndpointSlice port lists during configuration updates.
knowledge_type: intentional-design
---

# Scan EndpointSlice ports during Service normalization

For `discovery-endpointslice-port-matching`, the project chose to keep
`matching_endpoint_port` in the Gateway discovery coordinator. The expected
workload has fewer than eight ports on most Services and up to about 32 on
larger ones. These are workload assumptions, not API limits.

Each distinct valid Service port scans the admitted slices during epoch
preflight and publication. This can take O(S * P²) port comparisons per
pass for S slices advertising all P Service ports. The scan needs no
temporary port index and can stop at the first invalid slice for a section.
Requests consume the published selectors.

A local optimized microbenchmark timed one matching pass over 16 slices
advertising every Service port. At 2, 8 and 32 ports, median scan times were
0.39, 6.17 and 79.83 microseconds. The proposed per-pass hash index,
including construction, took 2.00, 8.04 and 33.40 microseconds respectively.
The measurement covered matching alone. Revisit if larger port lists become
common or representative update profiles show matching contributes materially
to publication latency.
