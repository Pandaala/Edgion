# gw-core-04: Enforce the HTTPRoute request deadline during upstream relay

**Deferred (P2).** Revisit when a workload needs a hard upper bound on response duration or a suitable Pingora deadline hook becomes available.

The [route contract](../../docs/en/user-guide/http-route/resilience/timeouts.md) gives `timeouts.request` one budget across retries. During peer setup, [`configure_peer_timeouts`](../../edgion-gateway/src/routes/http/proxy_http/pg_upstream_peer.rs) uses the remaining budget to cap connection establishment and individual reads and writes. Pingora restarts the read timer on each read. A backend sending a chunk every 100 ms can therefore keep a response open well past a 1 s route deadline.

On resumption, determine where the proxy can cancel an in-flight exchange at the original deadline, including while I/O is pending. Verify with HTTP/1 and HTTP/2 that expiry before final headers yields 504, expiry after headers interrupts the response, retries share the deadline, and `request: "0s"` permits the stream to finish.
