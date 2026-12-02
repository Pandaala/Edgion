---
name: redis-tls-endpoint-identity
description: Use when reviewing Redis TLS identity across seeds, discovery, failover and redirects.
knowledge_type: intentional-design
---

# Redis verifies the endpoint named by each topology connection

The accepted deployment contract for `new-04-redis-tls-verifies-discovered-ip-with-no-server-name-option`
requires the peer certificate to cover the configured or announced endpoint.
Gateway operators with DNS-only certificates can configure Redis to announce stable
node DNS names. An IP-only announcement requires the matching IP SAN. A deployment
with immutable IP announcements and DNS-only certificates remains unsupported.
See the [Redis operations guide](../../../../docs/en/ops-guide/infrastructure/connectors.md#tls-identity-for-discovered-nodes).

Redis LinkSys passes CA and optional client identity material through
`PreparedRedisTls::redis_tls_material`. Gateway's `Transport::connect` and
`Transport::cluster` pass the endpoint on to redis-rs. Version 1.8.1 uses the
host for the rustls server name and the resolved socket address for TCP.
This preserves per-node identity through topology changes and keeps dialing
under the existing [egress policy](../regression-guards/redis-dial-time-egress-policy.md).

A shared override would require all affected peer certificates, including the
Sentinels, to cover the configured name. Chain-only verification would also
accept certificates issued by the trusted CA for unrelated names. Redis LinkSys
supports neither mode. Revisit the override if a required deployment cannot
change its announcements or certificates, or if redis-rs adds a name override
covering both direct connections and SDK-owned Cluster connections.

## Verification

A one-off Redis 7.4.11 fixture exercised the Gateway's `RedisLinkClient` with
one trusted private CA, a leaf containing only `DNS:localhost`, distinct node
ports and the test resolver's loopback allowance. A direct DNS connection
succeeded and the same endpoint dialed by IP failed TLS verification. After a
single Sentinel promoted the replica, the original client wrote to the new
primary and a direct read there confirmed the value. Switching the Sentinel
reply to an IP prevented a fresh client from initializing with the same CA.
In a three-primary Cluster, a live slot migration returned `ASK` with a DNS
target; the client wrote and read the key through the redirect. This run
covered ASK and single-Sentinel failover. It did not exercise MOVED, independent
per-node certificates or discovery among multiple Sentinels.
