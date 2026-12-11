---
name: inbound-proxy-same-port-overlap-scan
description: Review the accepted cost of same-port binding overlap checks when publishing inbound PROXY policy.
knowledge_type: intentional-design
---

# Same-port overlap scans during inbound PROXY policy publication

## Conclusion and scope

The maintainer accepted the configuration-path cost of scanning blocked
bindings within each port in `aggregate_snapshot`. The P3 follow-up
`05-index-blocked-addresses` is closed by acceptance of that cost. The
[inbound PROXY policy isolation contract](../../../01-architecture/02-gateway/inbound-proxy-policy-isolation.md)
still requires direct overlap checks for both declared and retained TCP binds.

## Rationale and evidence

`GatewayHandler` passes the scoped Gateway snapshot to `observe_snapshot` on
full and incremental publication. `add_gateway_contributions` resolves one
effective bind IP per Gateway from `edgion.io/local-bind-ip` or the process
default. Each TCP listener adds its port to that IP. `Gateway.spec.addresses`
does not supply these bind addresses. The
[deployment configuration](../../../02-features/02-config/01-gateway-config.md)
describes single-Gateway scope and shared processes with explicit local IPs.

`aggregate_snapshot` deduplicates original invalid or conflicting addresses
by port in `blocked_by_port`. Gateways sharing the same effective IP on a port
therefore contribute at most one blocked address for that IP and port. Each
candidate lookup checks that port's set with `socket_bindings_overlap`. The
same predicate is used by startup bind validation and implements exact,
wildcard, IPv4-mapped IPv6, and dual-stack overlap. A declaration blocked by
overlap does not become a source for further isolation.

## Alternatives and limits

With `V` candidate lookups and `B` distinct, disjoint blocked addresses on
one port, the scan can perform `V * B` comparisons. On update this work occurs
under the policy state lock before `observe_snapshot` sets listener admission
flags. Connection admission reads the flag atomically at entry. Reaching the
large case requires many different effective IPs on the same port in one
process and many original blocked addresses in the snapshot. Deployment
frequency and wall-clock cost have not been measured.

An exact-address and wildcard index could reduce lookup work. The accepted
choice retains the port sets and direct predicate calls for the expected
deployment scale. It avoids maintaining an index that must preserve the same
cross-family and wildcard semantics.

## Verification and re-evaluation

Source inspection traced full and incremental publication through aggregation
to the admission flag. `cargo test --offline -p edgion-gateway --lib
runtime::server::proxy_protocol_policy::tests` passed all 29 tests. In
particular, the tests cover direct overlap without propagation and withdrawal
of a retained socket after removal or a same-key move. The tests do not
measure publication latency.

Re-evaluate if a supported deployment expects many distinct same-port bind
IPs per process, a measurement shows overlap scans materially delay admission
updates, or binding configuration gains more than one IP per Gateway.

## Resolution references

- `05-index-blocked-addresses` (gw-core3-01 follow-up review), P3 performance
  task closed by explicit acceptance of the existing configuration-path cost.
