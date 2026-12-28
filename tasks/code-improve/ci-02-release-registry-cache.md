# IMPROVE-CI-02 — Make the release build consume its warmed Cargo registry cache

- **ID** IMPROVE-CI-02
- **Disposition** confirmed
- **Severity** medium
- **Location** `.github/workflows/build-image.yml:19-80`, `.github/actions/setup-rust/action.yml:58-67`

## Summary

Align the registry cache producer with both release architecture jobs.

## Details

`prepare-cargo-cache` runs the local setup action with prefix `cargo-registry` before `cargo fetch --locked`. Its key includes runner OS and toolchain. The matrix disables this action cache, then restores a standalone `cargo-registry-<hash>` key with a `cargo-registry-` fallback. Neither matches the producer's `Linux-cargo-registry-1.99.1-<hash>` key.

## Impact

The matrix waits for a warmup whose entry it cannot restore. Earlier matrix runs may independently populate their own cache. On a cold run both architectures can repeat dependency downloads.

## Suggested fix

Use identical registry-only inputs in both calls to the local setup action, including toolchain, key prefix and the registry and git paths. Remove the redundant standalone registry step. Keep the architecture-specific target cache separate and preserve required system dependencies, target installation, locked builds and release gates.

## Acceptance and verification

- Parse and lint the workflow. Compare expanded keys, restore prefixes and path lists for both architectures with identical runner, toolchain and lock inputs. Test a lock change and verify the fallback is reachable.
- Confirm the target cache remains distinct per target triple. Check restore logs at the next authorized run without publishing artifacts as part of this task.

## Notes

See `skills/09-misc/cicd/02-github-workflow.md`. This is the manually dispatched image workflow. Leave other consumers of the shared action unchanged.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
