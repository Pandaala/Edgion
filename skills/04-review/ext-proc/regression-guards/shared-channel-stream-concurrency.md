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
RPC directly. Clients with the same normalized authority, effective TLS identity
and egress policy share their transport. Each matched entry owns its stream
through its enabled phases. The first exchange includes the lazy RPC in the
configured message deadline. Peer concurrency limits can delay that exchange.
The Gateway has no target-level quota bounding live local stream objects.

The external processor concurrency regression holds 65 requests at a processor
barrier before releasing any of them. A test that only creates lazy local
streams cannot establish that they reached the processor. Re-evaluate if
transport ownership, first-exchange deadlines or local admission change.

During verification, all 166 Gateway ExtProc unit tests and all 35 ExtProc
full-test cases passed. The external Go processor observed 65 waiting streams
with zero releases, then accepted a replacement after one holder completed.
