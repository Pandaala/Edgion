---
name: redis-tls-endpoint-identity
description: Use when reviewing Redis TLS identity across seeds, discovery, failover and redirects.
knowledge_type: intentional-design
---

# Redis TLS endpoint matching is strict by default

For `new-04-redis-tls-verifies-discovered-ip-with-no-server-name-option`, the
default policy requires the peer certificate to cover the configured or
announced endpoint. Operators with DNS-only certificates can configure stable
node DNS names. A Redis LinkSys with immutable IP announcements may explicitly
set `spec.config.tlsVerifyHostname: false` to accept a valid certificate for a
different name. The trusted CA then defines which services can authenticate as
Redis. A dedicated CA limits that scope. Omission and explicit true both
require a name match.
See the [Redis operations guide](../../../../docs/en/ops-guide/infrastructure/connectors.md#tls-identity-for-discovered-nodes).

Redis LinkSys passes CA and optional client identity material through
`PreparedRedisTls::redis_tls_material`. Gateway's `Transport::connect` and
`Transport::cluster` pass the endpoint on to redis-rs. Version 1.8.1 uses the
host for the rustls server name and the resolved socket address for TCP.
All dials use the existing [egress policy](../regression-guards/redis-dial-time-egress-policy.md).

The exception applies only to endpoint-name mismatches on this connector.
Certificate-chain, validity and handshake signature checks still apply. The
actual Redis owner supplies the name policy alongside its prepared TLS material.
Direct dials apply it after installing redis-rs TLS certificates because
`Client::build_with_tls` replaces the address's TLS parameters. Cluster
connections also require the setting on `ClusterClientBuilder`. Recheck both
paths on redis-rs upgrades. A shared SNI override would require every peer to
present a certificate covering the same identity and is a separate capability.

When a strict update reaches the Gateway, a published client with hostname
verification disabled must stop accepting new commands even if the replacement
is waiting for credentials or fails its handshake. Ordinary equal-material
replays can still reuse the active client.

## Verification

The Redis topology suite's
`hostname_opt_out_preserves_trust_and_client_auth_across_topologies` exercised
the same DNS-only leaf by DNS and IP. Default and explicit strict checks
rejected the IP. With the same DNS seed, the default rejected an IP-announced
Sentinel primary and the opt-in connected. For Cluster, only the importer
lacks an IP SAN. Both clients can reach the source; the default rejects the
importer's certificate on ASK, and the opt-in writes and reads through that
redirect. The fixture waits for the source to advertise the importer's TLS
port before exercising the redirect with either client. The direct path
still rejected a wrong CA, an expired server certificate and a missing required
client certificate. Gateway store and runner tests verified synchronous
retirement with a pending Secret or failed preparation, rejection of a stale
candidate, and shutdown of the revoked generation.

Before the opt-in was introduced, a one-off Redis 7.4.11 fixture exercised the Gateway's `RedisLinkClient` with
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
