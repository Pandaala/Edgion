# IMPROVE-CI-04 — Stage identical package inputs once per build

- **ID** IMPROVE-CI-04
- **Disposition** confirmed
- **Severity** low
- **Location** `cicd/deploy/standalone/packaging/scripts/build_packages.py:72-80,111-140,212-232`

## Summary

Share staged source bytes across DEB and RPM manifests within one temporary package build.

## Details

The default `--format all` loop generates both formats for each product. Every `content` call enumerates the assets directory to find the next number and copies the source again. This repeats all three release binaries, Controller CRDs and shared documentation.

## Impact

Repeated copies add local disk writes and staging space. Recounting the directory for every file also scales quadratically in the number of content entries. Each package still needs its own manifest metadata.

## Suggested fix

Use an invocation-local source path to staged path lookup and monotonic numbering. Return a fresh manifest entry for every destination. Keep format-specific scripts and recovery files independent, and preserve config groups, modes, ownership and config semantics. Copy into the isolated stage without linking to live input files. Preserve the retained `--stage-only` layout if reuse would change its visible numbering.

## Acceptance and verification

- Compare resolved source bytes and all destination metadata for `deb`, `rpm` and `all`, including same-name files in different directories. Confirm each binary is copied once in the combined normal build. Exercise retained staging after inputs are removed.
- Validate both package formats on the supported matrix, including dependencies, hooks, service account ownership, WAF notices and lifecycle checks. Avoid assumptions about complete archive byte identity.

## Notes

See `cicd/deploy/standalone/packaging/README.md` and `.github/workflows/standalone-packages.yml`. Never share staging data across invocations.

Reviewed against `f95aa87a4` by a Sol analyst and two independent Astra reviewers. Static review only. Verification above is pending implementation.
