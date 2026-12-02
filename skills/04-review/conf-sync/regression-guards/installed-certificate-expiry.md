---
name: installed-certificate-expiry
description: Review conf_sync certificate expiry against installed transport identity, candidate publication, and shared EdgionTls validity metadata.
knowledge_type: regression-guards
---

# Certificate expiry follows the installed identity

## Conclusion and scope

Gateway `edgion_conf_sync_cert_expiry_timestamp_seconds{side="client"}` reports the
certificate installed for new conf_sync TLS dials. Healthy connections can outlive
a renewal and continue under their original authenticated session. `/metrics`
samples preprocessed validity and calls the
existing shared reporter through `GatewayMetrics`. No certificate I/O, PEM parsing,
new metric family, or separate Gateway expiry polling task is involved in a scrape.

The Gateway publishes validated dial credentials together with their leaf validity.
A rejected or partially read candidate cannot advance the gauge. Replacing a file
alone does not publish new validity. The file watcher and the physical dial path
can install a valid replacement, even while a pre-renewal Watch continues.
Explicit plaintext has no validity and no client-expiry series. Initialization
failure remains visible through startup errors and auto-CA retry diagnostics, with
no expiry claimed before a transport is installed.

EdgionTls and ordinary Gateway serving certificates carry the same `LeafValidity`
in their compiled identity. The common classifier preserves RFC 5280 inclusive
bounds and allocation-free handshake checks. Invalid EdgionTls updates that retain
the previous compiled generation retain its validity as well. This change adds no
serving-certificate metric and does not merge the different TLS stores.

## Rationale and evidence

The original `conf-sync-client-expiry-watch-installed-identity` task identified an
observability defect: disk certificate B could have a later expiry even while
rejected or stalled reload kept Channel A. The file-only source parsed B successfully
and could clear A's expiry alert. Existing `cert_reload_invalid` alerting covers
rejection, but cannot prove installation or cover a reload path that never runs.

Authority: [metrics contract](../../../03-coding/observability/01-metrics.md),
[Gateway link architecture](../../../01-architecture/03-controller-gateway-link/02-gateway-side.md),
and [graded rules](../../../00-design-rules.md) for unified mechanisms, secret safety,
atomic related state and Gateway metrics ownership.

Current sources: `edgion-common/src/{cert_util,grpc_tls,tls_validation}.rs`,
`edgion-gateway/src/conf_sync/conf_client/{grpc_client,client_tls}.rs`,
`edgion-gateway/src/observe/metrics/{api,registry}.rs`, and the compiled serving
identity consumers in `runtime/matching/tls.rs` and `tls/`.

## Alternatives and limits

Reading Secret or file expiry at scrape time still describes a candidate rather
than what each Gateway has loaded. Parsing certificate material on every scrape is
also unnecessary. Absolute installed expiry remains constant while Prometheus
`time()` advances, so stalled renewal still enters the alert window.

Controller reporting remains hourly from its live server identity; Gateway severity
transition logs now occur on scrapes. Prometheus absence/target-health monitoring is
needed when scrapes do not happen; this metric does not implement monitoring itself.
The [file-watcher decision](../intentional-design/conf-sync-cert-watch-mtime-length-signature.md)
describes proactive reload and the independent physical dial check.

The common client validity parser selects the first `CERTIFICATE` PEM block.
PEM decoder failures use fixed diagnostics rather than input-derived markers.
At Gateway startup this allows leading unrelated PEM blocks and uses the
configured trust roots to authenticate the Controller. The Controller verifies
the offered client chain, which may have a different issuer. On refresh,
`validate_identity` verifies the leaf issuer DN and signature directly against
the first CA PEM block. With a client leaf from A and only server CA B in the
Gateway trust file, a renewed A-signed leaf is rejected. The installed expiry
still describes the old leaf. The [rolling renewal procedure](../../../../docs/en/ops-guide/infrastructure/mtls.md#certificate-rotation)
therefore checks the staged leaf and a successful post-restart List on each replica.

ARCH-075 narrows the shared reload/provision gate to require CERTIFICATE labels
on the first decoded leaf and CA PEM blocks. A relabeled certificate prefix must
not validate while rustls skips it and installs a different leaf. Fixed label
diagnostics contain no supplied marker or material. Accepted normal leaf-first
chains retain first-block validation and Controller metadata selection. Invalid reloads
leave the installed identity, validity, serial and trust token unchanged. This
restriction does not adopt the historical validator-only selector migration below
or change trust-root bundle membership and chain policy.

## Verification and re-evaluation

The deployment verifier formerly allowed matching startup expiries to pass P2.2
(`conf-sync-require-observed-renewal-for-verification`). P2.2 now requires P2.1
to observe two different, nonempty client leaf serials in the same run. Without
that evidence it reports SKIP, including for standalone `--check P2.2`. A Gateway
restart can fail P2.1 after the serial change and still allow P2.2 to check the
installed expiry on every pod.

The [shell regression test](../../../../cicd/checks/tests/conf_sync_renewal_verifier_test.sh)
passed with simulated Secret reads and pod metrics for missing rotation evidence,
a witnessed renewal, a Gateway restart, and one stale replica.
For `conf-sync-verify-renewal-across-generations`, P2.2 refreshes the target
leaf each polling round and confirms identical Secret certificate bytes after
all pod samples match. A slow replica can skip an intermediate generation.
The regression also covers a successor with an earlier expiry and a Secret
change during a matching scrape. Pod metrics distinguish expiries only;
certificates with equal expiries cannot be distinguished on the pod side.

At the 2026-10-05 checkpoint, `edgion-gateway/tests/conf_sync_cert_expiry.rs` drove production initialization,
TLS reload and the real in-process metrics router through stalled reload, mismatched
key rejection, successful replacement and vanished files. It also covers missing
auto-CA material and explicit plaintext. Channels stay lazy: this test does not prove
remote mTLS handshakes or filesystem notification delivery.

The publication tests at that checkpoint asserted pending/cancelled publication and stale-result
metadata boundaries. EdgionTls retention tests assert compiled identity and validity
remain together. Shared validity tests cover inclusive bounds and saturated remaining
time, first-CERTIFICATE selection and sanitized malformed-PEM errors.

Historical verification on 2026-10-05:

- Common library filters: `cert_util::tests` 6 passed, `tls_validation::` 35 passed,
  `grpc_tls::` 5 passed, `conf_sync::cert_expiry_watch::` 20 passed.
- Gateway library filters (serial): `conf_sync::conf_client::` 30 passed and
  `tls::` 241 passed.
- Gateway integration targets: `conf_sync_cert_expiry`, `conf_sync_payload_client`
  and `conf_sync_failover`, each 1 passed. The existing payload client test uses
  owned fake peers with real mTLS for initial connection, recovery and TLS reload;
  it does not prove the new mixed-prefix fixture over a remote handshake.
- `cargo fmt --all`, `cargo check --workspace --all-targets`, and
  `cargo clippy --workspace --all-targets` passed. Agent docs, SSA force, metric
  inventory, Pingora source policy, Gateway API transform contract, unit-test
  layout, Gateway tracing and diff whitespace guards passed.
- Independent Astra review returned LGTM after first-CERTIFICATE selection,
  sanitized PEM diagnostics and metric-name corrections. An intermediate
  validator change was withdrawn after review identified Controller metadata
  consumers with a different selection policy; the validator was unchanged at
  that checkpoint. ARCH-075 subsequently added the label restriction above.

No full workspace test suite, filesystem-notify scenario or shared
Gateway/Controller end-to-end run is claimed.

The Channel and dial credential lifetimes diverged under
`conf-sync-client-cert-watcher-baseline`. Re-evaluate if TLS credentials and
validity can be published independently again, the scrape source changes, or
plaintext can acquire a client expiry series.

## Resolution references

- `conf-sync-client-expiry-watch-installed-identity` — installed identity reporting, 2026-10-05.
- `conf-sync-document-split-issuer-client-renewal` — corrected the operator procedure.
  The Gateway `client_tls` unit tests cover split-issuer startup and expired fallback;
  the shared validator tests cover wrong-CA rejection. These exercise local
  selection and validation. Revisit the procedure if startup or refresh changes
  how it selects the client issuer.
- `D0018` — campaign pointer to the original installed-identity investigation.
