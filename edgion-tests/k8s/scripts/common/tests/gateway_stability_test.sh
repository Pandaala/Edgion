#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MAIN_RUNNER="${SCRIPT_DIR}/../../run_k8s_integration.sh"
TEMP_DIR="$(mktemp -d)"
trap 'rm -rf -- "${TEMP_DIR}"' EXIT

fail() {
  echo "ERROR: $*" >&2
  exit 1
}

sed -n '/^wait_gateway_stable() {$/,/^}$/p' "${MAIN_RUNNER}" > "${TEMP_DIR}/helper.sh"
source "${TEMP_DIR}/helper.sh"
declare -F wait_gateway_stable >/dev/null || fail "missing Gateway stability helper"

running='{"metadata":{},"status":{"phase":"Running"}}'
deleting='{"metadata":{"deletionTimestamp":"2026-01-01T00:00:00Z"},"status":{"phase":"Running"}}'
pending='{"metadata":{},"status":{"phase":"Pending"}}'
stable="{\"items\":[${running}]}"
mixed="{\"items\":[${running},${deleting}]}"
empty='{"items":[]}'

# Descriptor 3 advances across command substitutions, once per JSON request.
kubectl() {
  local response
  case "$*" in
    "--request-timeout=10s get pods -n edgion-system -l app=edgion-gateway -o json")
      echo list >> "${TEMP_DIR}/calls"
      IFS= read -r response <&3 || return 1
      if [[ "${response}" == error ]]; then
        echo "${stable}"
        return 1
      fi
      echo "${response}"
      ;;
    "--request-timeout=10s get pods -n edgion-system -l app=edgion-gateway -o wide")
      echo wide >> "${TEMP_DIR}/calls"
      ;;
    *) echo "Unexpected kubectl arguments: $*" >&2; return 1 ;;
  esac
}

date() { echo "${elapsed}"; }
sleep() {
  echo "sleep $1" >> "${TEMP_DIR}/calls"
  elapsed=$((elapsed + 2))
}

elapsed=0
wait_gateway_stable 10 3<<EOF || fail "mixed and empty lists did not converge"
${mixed}
${empty}
${stable}
EOF
[[ "$(cat "${TEMP_DIR}/calls")" == $'list\nsleep 2\nlist\nsleep 2\nlist' ]] \
  || fail "expected one list per observation and two retries"

elapsed=0
: > "${TEMP_DIR}/calls"
wait_gateway_stable 10 3<<EOF || fail "deleting and pending lists did not converge"
{"items":[${deleting}]}
{"items":[${pending}]}
{"items":[${running},${pending}]}
EOF
[[ "$(cat "${TEMP_DIR}/calls")" == $'list\nsleep 2\nlist\nsleep 2\nlist' ]] \
  || fail "deleting or pending Pods incorrectly satisfied the wait"

for invalid in error '' '{' '{}' '{"items":{}}' '{"items":[null]}' "${stable} ${empty}"; do
  elapsed=0
  : > "${TEMP_DIR}/calls"
  if wait_gateway_stable 10 3<<< "${invalid}" > "${TEMP_DIR}/error" 2>&1; then
    fail "accepted an unreadable Pod list: ${invalid}"
  fi
  [[ "$(cat "${TEMP_DIR}/calls")" == list ]] || fail "retried a failed observation"
  grep -Fq 'Failed to read Gateway pods' "${TEMP_DIR}/error" || fail "missing read failure"
done

elapsed=0
: > "${TEMP_DIR}/calls"
if output="$(wait_gateway_stable 1 3<<< "${empty}"$'\n'"${mixed}")"; then
  fail "expected timeout"
fi
[[ "${output}" == *"in 1s (running=1, terminating=1)"* ]] || fail "lost final counts"
[[ "$(cat "${TEMP_DIR}/calls")" == $'list\nsleep 2\nlist\nwide' ]] || fail "lost timeout listing"

echo "OK: Gateway stability uses one Pod list per observation"
