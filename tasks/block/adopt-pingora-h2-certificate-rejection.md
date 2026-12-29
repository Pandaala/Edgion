# Adopt Pingora HTTP/2 certificate rejection recovery

## Meta

| Key | Value |
| --- | --- |
| Created | 2026-12-29 |
| Status | blocked |
| Resume condition | A published Edgion Pingora fork revision contains the tested HTTP/2 `InvalidCert` shutdown guard. |
| Type | bugfix |
| Priority | P2 |
| Issue | gw-infra2-01 follow-up, backend-san-h2-recovery |

## AI guide summary

The Gateway still selects Pingora `9eb88ed`. A local fix in
`pingora-proxy/src/proxy_h2.rs` marks the connection for shutdown when
`connected_to_upstream` returns `InvalidCert`. Until the dependency advances,
ongoing traffic can keep selecting an old rejected identity after the backend
rotates its certificate. See the [rotation evidence](../../skills/04-review/tls/regression-guards/backend-server-identity.md).

## Acceptance

- Verify the published guard and `h2_invalid_cert_retires_only_the_rejected_connection`
  regression. Advance the complete fork family under the
  [source policy](../../skills/04-review/supply-chain/mandatory-design/pingora-fork-branch-lock-policy.md).
  Verify locked Cargo metadata without local overrides.
- Repeat the live test against that locked Gateway. Use a single H2 backend
  that keeps connections open, a fixed address, SNI, trusted CA and explicit
  DNS SAN policy. Change only the served leaf from a mismatch to a match.
  Require zero application requests on the rejected connection, successful
  dispatch over a fresh handshake on the next sequential request before idle
  expiry, and reuse of the good connection.
- Keep chain validation and per-assignment SAN checks, valid multiplexing and
  H1 behavior intact. Run the source guard, Gateway build and relevant tests.
