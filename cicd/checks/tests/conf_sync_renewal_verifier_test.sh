#!/usr/bin/env bash
set -euo pipefail

source "$(dirname "${BASH_SOURCE[0]}")/../../deploy/kubernetes/scripts/verify_conf_sync_certs.sh"

# Exercise the real dispatcher and verdicts with two simulated Gateway scrapes.
require_prereqs() { :; }
apply_rotation() { :; }
before=AA
after=BB
logged=1
polled=0
restarted=0
stale_pod=""
leaf_serial() {
  if (( polled )); then echo "$after"; else echo "$before"; fi
}
wait_for_ctrl_log() { polled=1; (( logged )); }
gw_restart_snapshot() { echo "$(( polled && restarted ))"; }
generation_file="$TMPDIR_WORK/generation"
scenario=stable
secret_field() { cat "$generation_file"; }
cert_notafter() {
  case "$(cat "$1")" in
    B) echo "Jan  1 00:00:00 2030 GMT" ;;
    C) echo "Jan  1 00:00:00 2029 GMT" ;;
  esac
}
gw_pods() { printf '%s\n' gw-a gw-b; }
kc() {
  local expiry=1893456000
  if [[ "$(cat "$generation_file")" == C ]]; then expiry=1861920000; fi
  if [[ "$*" == *"/pods/gw-b:"* && "$(cat "$generation_file")" == B ]]; then
    case "$scenario" in
      skip-b) echo C > "$generation_file"; expiry=1 ;;
      change-during-scrape) echo C > "$generation_file" ;;
    esac
  fi
  if [[ -n "$stale_pod" && "$*" == *"/pods/${stale_pod}:"* ]]; then expiry=1; fi
  echo "edgion_conf_sync_cert_expiry_timestamp_seconds{side=\"client\"} ${expiry}"
}
sleep() {
  if [[ "$1" == 5 && "$scenario" == skip-b ]]; then
    SECONDS=$((SECONDS + 10))
  else
    SECONDS=$((SECONDS + 121))
  fi
}
for check in p2_3 p2_4 p2_5 p2_6 p2_7 p2_8 p2_9; do
  eval "$check() { :; }"
done

assert_result() {
  local expected="$1"
  if ! grep -Fq "$expected" "$TMPDIR_WORK/output"; then
    cat "$TMPDIR_WORK/output" >&2
    echo "Missing verifier result: $expected" >&2
    exit 1
  fi
}

expect_phase() {
  echo B > "$generation_file"
  (main --phase2) > "$TMPDIR_WORK/output"
  assert_result "[$1] P2.1:"
  assert_result "[$2] P2.2:"
  if [[ "$2" == SKIP ]]; then assert_result "serial change observed by P2.1"; fi
}

(main --check P2.2) > "$TMPDIR_WORK/output"
assert_result "[SKIP] P2.2: requires a client leaf serial change observed by P2.1"

logged=0 expect_phase FAIL SKIP
before="" expect_phase FAIL SKIP
after="" expect_phase FAIL SKIP
after=AA expect_phase FAIL SKIP
expect_phase PASS PASS
restarted=1 expect_phase FAIL PASS
stale_pod=gw-b expect_phase PASS FAIL
scenario=skip-b expect_phase PASS PASS
assert_result "current client certificate expiry (1861920000)"
# Both samples still report B, but the Secret changed before the last scrape
# finished. Expire the simulated deadline before a second pass can succeed.
scenario=change-during-scrape expect_phase PASS FAIL

echo "PASS: conf_sync renewal verifier"
