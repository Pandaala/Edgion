#!/usr/bin/env bash
# Run focused checks against the committed Edgion custom CRDs.
# Requires Cargo and Python 3 with PyYAML. Any failed check exits nonzero.
#
# Keep the target list limited to integration tests that inspect the custom
# CRD YAML. These static checks do not exercise Kubernetes admission.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
cd "${REPO_ROOT}"

python3 cicd/checks/check_open_extension_types.py
cargo test --locked -p edgion-resources \
    --test crd_coverage \
    --test crd_field_contract_parity \
    --test crd_pattern_canonical \
    --test flat_status_envelope \
    --test open_extension_types \
    --test plugin_crd_condition_coverage \
    --test plugin_crd_type_coverage \
    --test stream_plugin_crd_type_coverage \
    --test waf_request_body_crd \
    -- --nocapture
