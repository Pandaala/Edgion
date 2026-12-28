---
name: release-cargo-cache
description: Use when changing release dependency warmup, setup-rust cache inputs, or target isolation.
knowledge_type: regression-guards
---

# Release Cargo Cache Reuse Across Architectures

## Conclusion and scope

In the [manual image workflow](../../../../.github/workflows/build-image.yml),
`prepare-cargo-cache` runs `cargo fetch --locked` before the amd64 and arm64
`build-binaries` jobs. All three use the same `RUST_VERSION`, `cargo-registry`
prefix and ordered paths (`~/.cargo/registry`, `~/.cargo/git`) with caching enabled.
The separate `target` cache scopes both its key and restore prefix to the target triple.

## Rationale and evidence

The matrix previously disabled the shared cache and looked up `cargo-registry-<hash>`
with a `cargo-registry-` fallback. Neither matched the warmup's
`Linux-cargo-registry-<toolchain>-<hash>` key. A previous matrix cache could mask
the mismatch. Both stages now let [setup-rust](../../../../.github/actions/setup-rust/action.yml)
derive the primary key and restore prefixes. A lockfile change leaves the
toolchain-specific prefix available for partial reuse. Keep
[locked dependency resolution](../../supply-chain/mandatory-design/pingora-fork-branch-lock-policy.md)
on fetch and build regardless of cache availability.

## Verification and re-evaluation

`python3 cicd/checks/test_release_cargo_cache.py -v` caught the disabled caches
and extra registry step before the fix. Both tests passed afterward, including
key and path expansion, a simulated lockfile change and target isolation.
Actionlint v1.7.9 passed on the workflow. These checks establish matching inputs
only. Inspect both restore logs on the next authorized release to verify actual
hits within [GitHub cache scope](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching#restrictions-for-accessing-a-cache).
Recheck when runner OS, checkout contents, cache paths, action inputs or matrix targets change.

## Resolution references

- IMPROVE-CI-02 — confirmed and fixed in the release workflow.
