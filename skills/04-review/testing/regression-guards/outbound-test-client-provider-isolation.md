---
name: outbound-test-client-provider-isolation
description: Use when reviewing reqwest client construction in Gateway unit tests without binary startup.
knowledge_type: regression-guards
---

# Outbound test clients must run without prior Gateway or test setup

## Conclusion and scope

Elasticsearch bulk tests use `bulk_test_client` in
`edgion-gateway/tests/unit/link_sys/providers/elasticsearch/bulk_test.rs`.
It calls `build_outbound_client` with proxies disabled. The retry tests use
scripted responses and paused time. They build requests without sending
them and no longer need loopback timeouts.

Elasticsearch `probe_cluster_health_false_on_unreachable` uses the same factory
with proxies disabled and a failing DNS resolver. It asserts that the resolver
ran and the probe returned false without a real lookup or socket.

Two Elasticsearch apply tests exercise active `verify=false` configuration.
In `edgion-common/src/link_sys_core/tls.rs` this branch uses
`tls_backend_rustls()`, so reqwest needs a process provider. Each test tries
to install Ring before construction and tolerates an existing provider.
Keep the actual TLS selection and the construction-only audit assertion.

GeoIP updater tests that only build requests use `updater_test_client` in
`edgion-gateway/tests/unit/geoip/updater_test.rs`. It uses the same factory
with proxies disabled. Authorization sensitivity and conditional request
assertions need no global TLS setup. Download cycle tests still construct
the production updater through `GeoIpUpdater::new`.

## Rationale and evidence

With workspace reqwest's `rustls-no-provider`, even plain HTTP fixtures can
panic at client construction before request assertions run. A previous
test installing Ring can hide this. The shared factory's default path uses
`apply_default_http_tls` and an explicit per-client Ring provider, as described
in [shared outbound TLS loading](../../link-sys/regression-guards/shared-outbound-tls-loading.md).

## Alternatives and limits

Installing a provider for apply can mask missing setup elsewhere. Run ops
and bulk in fresh processes and avoid global initialization for fixtures
that can use the factory's default TLS path. Production TLS remains unchanged.

## Verification and re-evaluation

Before the ops and apply fix, the serial Elasticsearch filter passed 68 tests
and failed three at client construction. After the fix, the unreachable probe,
`actual_source_and_whole_active_pairing_precede_same_rv_and_zero_live_planning`
and `prepare_and_fingerprint_are_pure_while_construction_retains_skip_verify_audit`
each passed with `--exact` in a fresh Gateway library test process. The serial
Elasticsearch filter passed all 71 tests, bulk alone passed 30, and
`link_sys::` passed all 417 both serially and in parallel.

Historically, six of 27 bulk tests panicked in reqwest 0.13.5. After the factory fix,
each of the three `invalid_date_format_*` and three `test_send_bulk_request_*`
tests passed in a fresh Gateway library test process with its exact filter.
All 27 passed together both serially and in parallel, and all 28 passed with
the Etcd apply pairing test included. Recheck isolated filters when reqwest
features, default TLS construction or test setup changes.

Five direct `reqwest::Client::new()` calls caused nine GeoIP updater tests
to panic without a provider (31 passed, 9 failed). After replacing them,
`geoip::updater::tests::authorization_header_is_sensitive_before_storage_and_clone`
passed with `--exact` and all 40 `geoip::updater::` tests passed in a separate
Gateway library test process.

## Resolution references

- `isolate-elasticsearch-bulk-test-crypto-provider` (fixed, test setup only).
- `geoip-updater-test-client-provider` (fixed, test setup only).
- `link-sys-elasticsearch-test-crypto-provider` (Elasticsearch ops and apply test setup).
