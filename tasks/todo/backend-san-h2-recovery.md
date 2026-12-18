# Verify HTTP/2 recovery after backend SAN rejection

## Meta

| Key | Value |
|-----|-------|
| Created | 2026-12-18 |
| Status | pending |
| Type | bugfix |
| Priority | P2 |
| Issue | gw-infra2-01 follow-up |

## AI guide summary

Check whether a rejected HTTP/2 connection delays recovery when the backend
rotates its certificate without closing existing connections. This is a
source-level observation. No live rotation failure has been demonstrated.

## Evidence and scope

Pingora 9eb88ed can pool an HTTP/2 connection in
`pingora-core/src/connectors/http/v2.rs` before `proxy_h2.rs` calls
`connected_to_upstream`. A failed SAN result blocks dispatch on every attempt.
The H2 branch in `pingora-proxy/src/lib.rs` still calls `release_http_session`,
which can return an open connection to the idle pool. A changed policy uses
a different profile key, but replacing only the server certificate does not.

## Acceptance

- Keep an H2 connection open after a trusted certificate fails the configured
  SAN check. Rotate to a matching certificate without changing address, SNI
  or policy. Observe connection reuse and time to successful dispatch.
- Verify zero application requests on the rejected connection. If recovery
  stalls, assess rejection before pooling or targeted eviction in Pingora.
  Preserve chain checks, per-request rejection, valid multiplexing and H1 behavior.
