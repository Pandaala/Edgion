# IMPROVE-CI-03 — Share the product compilation path across image modes

- **ID** IMPROVE-CI-03
- **Disposition** confirmed
- **Severity** low
- **Location** `cicd/build-image.sh:374-438,767-828,1131,1250`, `cicd/checks/tests/build_image_feature_test.sh:89-111`

## Summary

Keep one implementation of product compilation for standard and controller-gateway images.

## Details

`compile_binaries` and `compile_controller_gateway_binaries` implement the same target and builder selection, Docker mounts, Cargo arguments, optional clean and FIPS verification. The differences are comments and mode-specific log text. Both modes intentionally build all three product binaries.

## Impact

A feature, toolchain mount or FIPS change must currently be kept in sync across two approximately 60-line implementations. The modes are mutually exclusive, so this is a maintenance improvement only.

## Suggested fix

Use a single compiler helper with explicit mode-specific messages, or narrow dispatch wrappers around a shared body. Preserve exact stage banners, failure handling, job caps, separate Cargo invocations, rebuild behavior and per-architecture FIPS verification. Keep test-image compilation and final image packaging separate.

## Acceptance and verification

- Update direct function callers in `build_image_feature_test.sh` together with the script. Keep independent standard and bundled dispatch coverage for ordinary and FIPS builds. Compare ordered mocked Docker arguments including target, feature flags, job cap and clean commands.
- Run `bash -n cicd/build-image.sh` and `bash cicd/checks/tests/build_image_feature_test.sh`. Exercise both architectures and compile-only paths without pushing images.

## Notes

See `skills/04-review/tls/regression-guards/boring-v5-fips-build-verification.md`. Do not change the supported builder or runtime feature policy.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
