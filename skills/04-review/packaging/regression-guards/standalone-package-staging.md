---
name: standalone-package-staging
description: Use when reviewing standalone DEB and RPM manifest inputs or retained stage layout.
knowledge_type: regression-guards
---

# Standalone package asset staging

## Conclusion and scope

In [build_packages.py](../../../../cicd/deploy/standalone/packaging/scripts/build_packages.py),
`main` creates one `PackageStage` per temporary directory. Normal builds copy
each source path once across all products and formats. Each call to `content`
returns a fresh entry with its own destination, file metadata and optional type.
The [package contract](../../../../cicd/deploy/standalone/packaging/README.md)
uses group root for DEB configuration files and the service group for RPM.
Both retain mode 0640 and `config|noreplace`.

## Rationale and evidence

Previously every entry enumerated the growing asset directory and copied its
input again. A counter now assigns filenames without scanning. The lookup
uses the full source path so equal basenames in different directories stay
distinct. Ordinary copies isolate the stage from later writes to live inputs.
Format-specific hooks and recovery helpers keep separate paths. Inspection
with `--stage-only` retains one numbered file per entry in manifest order.

## Verification and re-evaluation

`python3 -B cicd/checks/test_package_staging.py` passed for deb, rpm and all.
The tests substitute ELF validation and Docker, compare resolved manifests
including script bytes, check copy counts and read retained stages after
removing input binaries. A separate comparison with the previous script
matched all resolved manifests and retained files. In a combined build with
fixture binaries, copies dropped from 80 to 34 for the tested checkout.
The pinned nFPM image also packaged three ARM64 ELF fixtures in both formats.
Extracted binaries and Gateway WAF notices matched their sources.
These checks do not establish service lifecycle behavior or archive identity.
Use the [ARM64 matrix](../../../../cicd/deploy/standalone/tests/README.md)
for product validation. Revisit reuse if inputs change at the same path
during a build, staging becomes parallel or the retained layout changes.

## Resolution references

- IMPROVE-CI-04 — confirmed duplicate copies and repeated directory scans removed.
