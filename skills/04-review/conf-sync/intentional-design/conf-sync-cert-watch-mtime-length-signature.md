---
name: conf-sync-cert-watch-mtime-length-signature
description: Review the conf_sync file-watcher metadata filter and the independent credential check at each Gateway TLS dial.
status: accepted-tradeoff
finding_id: conf-sync-cert-watch-content-signature
closed: 2026-09-04
knowledge_type: intentional-design
---

# conf_sync certificate file signatures

## Conclusion and scope

The proactive file watchers use modification time and length to filter events on
the active certificate, key and CA paths. Parent-directory watches catch Kubernetes
Secret symlink swaps. A two-second debounce coalesces updates and a five-minute
backstop covers missed notifications. Identical sizes and timestamps can hide a
replacement from a metadata check. Reading or hashing PEM on every directory
event would increase work on unrelated filesystem activity.

On the Gateway, each physical TLS dial checks the files independently, including
tonic reconnects to the same address. A successful credential refresh leaves
active Watch and metadata streams open. The Controller's file watcher and its
trust-generation handling remain separate. Its auto-CA mode uses identity sync.

### Gateway withdrawal of Controller trust

For `conf-sync-retire-withdrawn-controller-trust`, the accepted policy is to
authenticate the Controller at the physical TLS handshake. When a valid refresh
removes a CA, `ClientTls::for_dial` supplies the updated trust configuration to
subsequent dials. An established HTTP/2 connection can still deliver Watch
updates and carry new RPCs until it closes, even if the removed CA was its
peer's only trust anchor. This preserves live configuration sync across changes
to the local trust bundle.

The same policy applies to a failover candidate that completed its handshake
before withdrawal. `ChannelManager::commit` can install that connection after
withdrawal if the installed channel and address-selection revision still match.
Revisit this decision if Gateway-local withdrawal must take effect on live
sessions or if promotion requires a fresh authentication decision.

## Rationale and evidence

The 2026-09-04 decision accepted a missed metadata-only-indistinguishable update
and an extra reload after a metadata touch. At that time Gateway reload replaced
the Channel and cancelled its generation. Changing this behavior was an explicit
re-evaluation trigger. `conf-sync-client-cert-watcher-baseline` exposed two
different misses even when the mount's metadata changed:

- The Gateway loaded A, then the watcher sampled B during startup and treated B
  as already installed.
- The watcher attempted B before its validity window, retained A on failure and
  nevertheless marked B as processed. Later checks skipped the now-valid B.

The Gateway reconciles after registering watches. The five-minute tick retries
an unchanged signature when the latest credential refresh failed. The watcher
and each physical dial update this per-client state under the same refresh lock.
A dial that uses cached credentials still records the failed file refresh.
A successful refresh from either path clears the retry state and the error gauge.
Same-signature directory events do not trigger these retries. The
physical dial checks again even if B has the same metadata as A.
`ClientTls` compares a digest of the three length-prefixed inputs to reuse its
installed TLS configuration when the bytes match, and checks the leaf's time
window before use. Changed material must pass `validate_identity`. The watcher
and dialer serialize the local read and install so an older read cannot roll
back a completed refresh. The [Gateway link architecture](../../../01-architecture/03-controller-gateway-link/02-gateway-side.md)
describes the separate address-selection and channel-generation lifetime.

## Verification and re-evaluation

The wire-level check is a healthy Watch across an ordinary renewal, followed
by a fresh TLS handshake that authenticates with the replacement certificate.
For early delivery, inspect the identity at handshakes both before and after the
new leaf becomes valid without changing the files again. Reconsider the metadata
filter if a supported mount preserves both attributes and operators need proactive
notification before the next dial. See the [Gateway credential contract](../../../02-features/02-config/01-gateway-config.md#conf_sync-client-cert-hot-reload-no-new-config-fields).

The `conf_sync_cert_rotation` integration test passed with a real mTLS peer.
It checked the certificate on the first dial and on each forced socket
replacement, delivered a second message on the original Watch after renewal,
and advanced the watcher's periodic timer after a real not-before boundary
without another file edit or dial. The `conf_sync_cert_expiry`, `conf_sync_failover`
and `conf_sync_payload_client` integration targets also passed.

The deployment verifier's P2.2 check uses the
[installed expiry and renewal evidence](../regression-guards/installed-certificate-expiry.md#verification-and-re-evaluation)
to check each Gateway after P2.1 observes a serial change. A successful startup
reconciliation already emits a reload log, so that log alone cannot establish
that a later renewal was loaded. Shell syntax and isolated two-pod metric
checks passed for both matching expiries and one stale replica. These checks
did not run a live Kubernetes deployment.

## Resolution references

- `conf-sync-cert-watch-content-signature` (2026-09-04): retained metadata filtering.
- `conf-sync-client-cert-watcher-baseline`: corrected startup reconciliation and
  retry of temporarily invalid credentials. Ordinary renewal preserves healthy streams.
- `conf-sync-retry-dial-detected-cert-errors`: a watcher-local retry flag missed
  dial-only failures. The real mTLS rotation test covers an unreadable key,
  successful cached handshake, same-signature restoration and gauge recovery on
  the original stream. The watcher wakeup test covers directory noise while a
  retry is pending.
