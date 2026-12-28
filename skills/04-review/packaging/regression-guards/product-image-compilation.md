---
name: product-image-compilation
description: Use when changing product compilation in the standard and controller-gateway Docker image modes.
knowledge_type: regression-guards
---

# Product compilation across Docker image modes

## Conclusion and scope

In [build-image.sh](../../../../cicd/build-image.sh), both product modes call
`compile_product_binaries` once per selected architecture. The mode selects log
text. The first locked Cargo invocation builds Controller and CLI together.
The second builds Gateway alone so explicit Gateway features apply only there.
Both modes forward the optional host job cap, clean the selected target first
on `--rebuild`, and run the [FIPS verification](../../tls/regression-guards/boring-v5-fips-build-verification.md)
for each explicit FIPS build before `--compile-only` returns.

## Rationale and evidence

The two mutually exclusive paths previously maintained equivalent compiler
bodies. A change to mounts, target selection or verification could reach only
one mode. Sharing the compiler preserves the [Docker build contract](../../../09-misc/cicd/01-docker-build.md)
while keeping stage banners and final packaging in their own branches.
Test images use a different set of binaries and retain their own compiler.

## Verification and re-evaluation

`bash -n cicd/build-image.sh` and
`bash cicd/checks/tests/build_image_feature_test.sh` passed. The test drives
both compile-only entry points for amd64 and arm64, compares ordered mock Docker
arguments across modes and checks them against expected calls. Separate
before/after mock runs also matched logs and exit statuses on builder, compiler
and verification failures. These checks do not build images or exercise TLS.
Re-evaluate if either product mode changes its binary set, features or builder.

## Resolution references

- IMPROVE-CI-03 — confirmed duplication removed from the product compiler.
