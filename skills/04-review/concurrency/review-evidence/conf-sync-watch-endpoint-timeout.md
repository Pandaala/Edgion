---
name: conf-sync-watch-endpoint-timeout
description: Distinguish TLS handshake, RPC response headers and established stream deadlines on the Gateway conf_sync channel.
knowledge_type: review-evidence
---

# Gateway conf_sync connection and Watch timeouts

The Gateway configures the following phases in `build_endpoint` using the
same transport timeout (10 seconds in the production CLI):

- `Endpoint::connect_timeout` bounds TCP connection establishment.
- `ClientTlsConfig::timeout` bounds the TLS handshake after TCP connects.
  Without this setting, a metadata reconnect could wait for TLS and never
  reach the coordinator's normal retry path.
- `Endpoint::timeout` bounds a dispatched RPC's wait for response headers.
  In tonic 0.14.9, `GrpcTimeout` starts its timer in `call`. While a lazy
  channel is still connecting, its readiness check can precede that timer.

Each limit applies to its own phase. An established Watch may remain idle
beyond the handshake timeout. The metadata stream has its own first-event
deadline. The unary `GetServerInfo` probe separately bounds its complete
response, including the body.
The [per-kind List deadline](../../conf-sync/regression-guards/list-response-deadline.md)
also covers the complete unary response and has its own Gateway setting.

## Evidence and limits

The historical h2-grpc-06 review (2026-05-18, tonic 0.12.3) found that the
endpoint timeout already covered response headers on a ready connection.
Its conclusion applies to that phase. The TLS handshake is governed by
`transport/channel/service/tls.rs` in tonic 0.14.9.

The [mTLS transport test](../../../../edgion-gateway/tests/conf_sync_payload_client.rs)
delays a handshake during metadata connection establishment, checks that the
Gateway switches peers, and receives a later metadata update after the
handshake budget has elapsed. The [failover test](../../../../edgion-gateway/tests/conf_sync_failover.rs)
covers a stalled unary body. Recheck the respective timeout owners when
upgrading tonic or changing the connector.
