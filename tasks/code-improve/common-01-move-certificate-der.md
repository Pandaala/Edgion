# IMPROVE-COMMON-01 — Move decoded certificate buffers into validation results

- **ID** IMPROVE-COMMON-01
- **Disposition** confirmed
- **Severity** low
- **Location** `edgion-common/src/tls_validation.rs:83-120,639-650`

## Summary

Transfer owned PEM contents into the returned DER buffers after validation.

## Details

The bundle parser validates each parsed certificate and pushes `pem.contents.clone()` into its result. `parse_leaf_cert` also clones `pem.contents` before parsing validity. In each case the local PEM owner is discarded and its contents are already an owned vector.

## Impact

The extra buffer allocation and byte copy apply per decoded certificate in a bundle and to the leaf helper. This is configuration-time work. It does not involve copying private keys.

## Suggested fix

Move the contents after the bundle DER remainder and count checks. Move the leaf contents into `der_data` and borrow that buffer for the existing validity extraction. Keep both parsers and their distinct acceptance and error rules unchanged.

## Acceptance and verification

- Run `cargo test -p edgion-common --lib tls_validation` plus existing CA bundle and certificate-chain tests. Compare bytes, order, duplicate handling, time bounds, malformed and trailing input, byte and certificate-count limits.
- Verify neither site clones the decoded vector and no new ownership or lifetime API is introduced.

## Notes

See `skills/04-review/tls/regression-guards/ca-bundle-multi-pem.md`. Keep strict serving-chain and existing key-match checks intact.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
