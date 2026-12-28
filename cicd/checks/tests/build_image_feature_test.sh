#!/usr/bin/env bash

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../../build-image.sh
source "${SCRIPT_DIR}/../../build-image.sh"

assert_fips_detected() {
    GATEWAY_FEATURES=$1
    if ! gateway_features_include fips; then
        echo "ERROR: fips was not detected in feature list: ${GATEWAY_FEATURES}" >&2
        exit 1
    fi
}

assert_fips_absent() {
    GATEWAY_FEATURES=$1
    if gateway_features_include fips; then
        echo "ERROR: approximate feature name was detected as fips: ${GATEWAY_FEATURES}" >&2
        exit 1
    fi
}

assert_fips_detected "allocator-jemalloc,fips"
assert_fips_detected "allocator-jemalloc fips"
assert_fips_detected $'allocator-jemalloc\tfips'
assert_fips_absent "allocator-jemalloc,fips-extra"
assert_fips_absent "allocator-jemalloc,not-fips"

if [[ "$(builder_image_tag linux/arm64)" != "edgion-builder:linux-arm64" ]]; then
    echo "ERROR: ordinary arm64 builder tag changed unexpectedly" >&2
    exit 1
fi
if [[ "$(builder_image_tag linux/amd64)" != "edgion-builder:linux-amd64" ]]; then
    echo "ERROR: amd64 builder tag changed unexpectedly" >&2
    exit 1
fi

scratch=$(mktemp -d)
trap 'rm -rf "${scratch}"' EXIT

# main exits on --compile-only. Capture one argument per line outside its
# subshell, including the host cap that Docker passes through by name.
docker() {
    printf '%s\n' "jobs=${CARGO_BUILD_JOBS-unset}" "$@" >&3
}

expected_arch() {
    local arch=$1 target=$2 jobs=$3 features=$4 rebuild=$5
    local builder="edgion-builder:linux-${arch}"
    local release="/project/target/${target}/release"
    local mounts=(
        --platform "linux/${arch}"
        -v "${PROJECT_DIR}:/project"
        -v "${HOME}/.cargo/registry:/usr/local/cargo/registry"
        -v "${HOME}/.cargo/git:/usr/local/cargo/git"
        -v "edgion-rustup-${arch}:/usr/local/rustup"
        -w /project
    )
    local build="cargo build --locked --release --target \"${target}\""
    local command="${build} -p edgion-controller --bin edgion-controller -p edgion-cli --bin edgion-cli"
    command+=" && ${build} -p edgion-gateway --bin \"edgion-gateway\""
    if [[ "${features}" != default ]]; then
        command+=" --no-default-features --features \"${features}\""
    fi
    if [[ "${rebuild}" == --rebuild ]]; then
        command="cargo clean --target \"${target}\" && ${command}"
    fi

    printf '%s\n' "jobs=${jobs}" build --platform "linux/${arch}" --build-arg "RUST_VERSION=${RUST_VERSION}" \
        -t "${builder}" -f "${PROJECT_DIR}/cicd/docker/Dockerfile.builder" "${PROJECT_DIR}"
    printf '%s\n' "jobs=${jobs}" run --rm -e CARGO_BUILD_JOBS "${mounts[@]}" "${builder}" bash -c "${command}"
    if [[ "${features}" == allocator-jemalloc,fips || "${features}" == allocator-jemalloc,fips,full ]]; then
        printf '%s\n' "jobs=${jobs}" run --rm "${mounts[@]}" \
            -e "EDGION_GATEWAY_BIN=${release}/edgion-gateway" \
            -e "EDGION_CONTROLLER_BIN=${release}/edgion-controller" \
            -e "EDGION_CLI_BIN=${release}/edgion-cli" \
            -e EDGION_EXPECT_FIPS_MODULE=1 "${builder}" bash edgion-tests/integration/scripts/integration/test_fips_policy.sh
    fi
}

assert_product_builds() {
    local FEATURES=$1 jobs=$2
    shift 2
    local args=(--arch amd64,arm64 --compile-only "$@")
    {
        printf '%s\n' "jobs=${jobs}" info "jobs=${jobs}" buildx version
        expected_arch amd64 x86_64-unknown-linux-gnu "${jobs}" "${FEATURES}" "${1-}"
        expected_arch arm64 aarch64-unknown-linux-gnu "${jobs}" "${FEATURES}" "${1-}"
    } >"${scratch}/expected"

    (main "${args[@]}") >"${scratch}/standard.log" 3>"${scratch}/standard"
    (main --controller-gateway "${args[@]}") >"${scratch}/bundle.log" 3>"${scratch}/bundle"
    diff -u "${scratch}/standard" "${scratch}/bundle"
    # Ignore indentation in the multiline Cargo command, preserving argv boundaries.
    sed -E '/^cargo / { s/ +/ /g; s/ $//; }' "${scratch}/standard" >"${scratch}/actual"
    diff -u "${scratch}/expected" "${scratch}/actual"

    grep -Fq 'Stage 2: Compiling binaries' "${scratch}/standard.log"
    grep -Fq 'Controller-Gateway: Compiling backend binaries' "${scratch}/bundle.log"
    grep -Fq 'Compilation completed (--compile-only)' "${scratch}/standard.log"
    grep -Fq 'Controller-gateway compilation completed (--compile-only)' "${scratch}/bundle.log"
    local arch
    for arch in amd64 arm64; do
        grep -Fq "Compiled binaries for ${arch}" "${scratch}/standard.log"
        grep -Fq "Compiled controller-gateway binaries for ${arch}" "${scratch}/bundle.log"
    done
}

unset CARGO_BUILD_JOBS
assert_product_builds default unset
assert_product_builds default unset --rebuild

export CARGO_BUILD_JOBS=2
assert_product_builds allocator-jemalloc,fips 2
assert_product_builds allocator-jemalloc,fips,full 2
assert_product_builds allocator-jemalloc,fips,full 2 --rebuild

# Test images must ignore even an explicitly configured FIPS Gateway.
FEATURES=allocator-jemalloc,fips,full
configure_gateway_features
compile_test_binaries arm64 false >/dev/null 3>"${scratch}/test-images"
grep -Fxq 'edgion-builder:linux-arm64' "${scratch}/test-images"
grep -Fxq 'CARGO_BUILD_JOBS' "${scratch}/test-images"
if grep '^jobs=' "${scratch}/test-images" | grep -vx 'jobs=2' ||
    grep -E 'EDGION_EXPECT_FIPS_MODULE|BORING_BSSL_FIPS_SOURCE_PATH|INCLUDE_BORINGSSL_FIPS_SOURCE|BORINGSSL_FIPS_|edgion-builder:linux-arm64-fips' "${scratch}/test-images"; then
    echo "ERROR: test images changed the job cap or enabled FIPS" >&2
    exit 1
fi

echo "OK: product build dispatch, ordered Docker arguments, optional jobs and FIPS verification passed"
