# IMPROVE-RESOURCES-02 — Borrow the HTTPRoute ExternalAuth value during format selection

- **ID** IMPROVE-RESOURCES-02
- **Disposition** confirmed
- **Severity** low
- **Location** `edgion-resources/src/resources/http_route.rs:745-761`

## Summary

Avoid cloning the entire JSON object when probing the internal ForwardAuth shape.

## Details

`HTTPRouteExternalAuth::deserialize` checks for upstream keys first. Otherwise it passes `value.clone()` to the permissive ForwardAuth decoder so the original remains available as `Upstream` if decoding fails.

## Impact

The internal and failed-probe paths duplicate the complete input tree. Internal sync configurations can contain resolved material. Objects identified by an upstream key already bypass this copy.

## Suggested fix

Deserialize `ForwardAuthConfig` from `&value` after the existing discriminator check. Retain the boxed typed result on success and the exact original value on failure. Keep the `backendRef`, `protocol`, `http` and `grpc` precedence, including mixed objects.

## Acceptance and verification

- Run `cargo test -p edgion-resources --lib external_auth` and Controller HTTPRoute validation tests. Compare typed internal input, each upstream marker, a mixed object with `decision`, and an invalid internal candidate with unknown nested data.
- Assert the raw fallback round-trips and unsupported auth still invalidates only the affected rule. Preserve conf_sync and admin redaction behavior.

## Notes

See `edgion-resources/tests/unit/resources/http_route_test/source_version_tests.rs:46`. This is independent of status-envelope decoding. Avoid logging input and do not claim credential erasure.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
