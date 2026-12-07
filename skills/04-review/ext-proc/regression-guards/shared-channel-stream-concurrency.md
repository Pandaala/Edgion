---
name: shared-channel-stream-concurrency
description: Use when changing ExtProc target sharing, stream creation or first-exchange deadlines.
knowledge_type: regression-guards
---

# Concurrent streams on a shared processor channel

In `gw-ext-02`, a target-owned semaphore let 64 long-lived streams occupy all
slots even while waiting for the proxied upstream. Another request could fail
locally after 100 ms or less before the processor received a message.

`ExtProcClient::open_stream` now creates the request channel and lazy Process
RPC directly. Clients with the same target kind, normalized authority, effective
TLS identity and egress policy share their target runtime. Each matched entry owns its stream
through its enabled phases. The first exchange includes the lazy RPC in the
configured message deadline. Peer concurrency limits can delay that exchange.
The Gateway has no target-level quota bounding live local stream objects.

The external processor concurrency regression holds 65 requests at a processor
barrier before releasing any of them. A test that only creates lazy local
streams cannot establish that they reached the processor. Re-evaluate if
transport ownership, first-exchange deadlines or local admission change.

During the original gw-ext-02 verification, all 166 Gateway ExtProc unit tests and all 35 ExtProc
full-test cases passed. The external Go processor observed 65 waiting streams
with zero releases, then accepted a replacement after one holder completed.

## Service destinations

In gw-ext-02b a single healthy authority channel carried all new RPCs to the
same connected peer. The authority form remains useful for an external logical
service or an L7 balancer. A single ClusterIP provides no per-RPC Pod guarantee.
The explicit same-namespace Service reference instead consults the published
TCP Service port section at the first exchange, selects a ready serving socket
and reuses its pinned channel. Endpoint removal changes new selections. An
active RPC retains its own stream through completion or failure. New dials,
including reconnects, apply endpoint and outbound admission. TLS uses the
Service name, independent of the socket.

The channel cache bounds reusable entries, including with more ready sockets
than cache slots. It never restricts the number of live local RPCs. Verify
distribution at two live processors while a transaction remains open, address
withdrawal, per-socket reuse, reconnect and certificate identity. Re-evaluate
on changes to endpoint discovery, cache identity or tonic connector behavior.
See the [transport specification](../../../../docs/en/dev-guide/ext-proc-service-ref.md).

Run `cargo test -p edgion-gateway --test ext_proc_service_transport` for live
processor distribution, readiness withdrawal, channel reuse and TLS identity.
The `client::service_ref` unit tests cover cache rollover across 66 ready
sockets and namespace/target-kind isolation.
