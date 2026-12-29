#!/usr/bin/env bash
# Isolated file-system integration for inbound PROXY protocol references,
# listener isolation and recovery, live policy changes, and socket topology.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../../.." && pwd)"
UTILS_DIR="${REPO_ROOT}/edgion-tests/integration/scripts/utils"
# shellcheck source=../utils/conf_sync_certs.sh
source "${UTILS_DIR}/conf_sync_certs.sh"
# shellcheck source=../utils/isolated_ports.sh
source "${UTILS_DIR}/isolated_ports.sh"
isolated_load_ports proxy_protocol_policy_lifecycle
isolated_require_ports \
    CTRL_ADMIN_PORT CTRL_GRPC_PORT CTRL_PROBE_PORT GW_ADMIN_PORT \
    GW_PROBE_PORT GW_METRICS_PORT CTRL_METRICS_PORT LISTENER_PORT \
    TEST_SERVER_PORT HEALTHY_LISTENER_PORT REPLACEMENT_PORT

BIN_DIR="${REPO_ROOT}/target/debug"
GATEWAY_BIN="${EDGION_GATEWAY_BIN:-${BIN_DIR}/edgion-gateway}"
CONTROLLER_BIN="${EDGION_CONTROLLER_BIN:-${BIN_DIR}/edgion-controller}"
TEST_SERVER_BIN="${EDGION_TEST_SERVER_BIN:-${BIN_DIR}/test_server}"

for bin in "$GATEWAY_BIN" "$CONTROLLER_BIN" "$TEST_SERVER_BIN"; do
    [ -x "$bin" ] || { echo "ERROR: missing executable $bin" >&2; exit 1; }
done
for tool in curl nc lsof python3; do
    command -v "$tool" >/dev/null 2>&1 || { echo "ERROR: missing tool $tool" >&2; exit 1; }
done
if find "$REPO_ROOT/edgion-gateway/src" "$REPO_ROOT/edgion-resources/src" \
    -type f -newer "$GATEWAY_BIN" -print -quit | grep -q .; then
    echo "ERROR: $GATEWAY_BIN is older than Gateway/resource sources; rebuild before using this script as evidence" >&2
    exit 1
fi
if find "$REPO_ROOT/edgion-controller/src" "$REPO_ROOT/edgion-resources/src" \
    -type f -newer "$CONTROLLER_BIN" -print -quit | grep -q .; then
    echo "ERROR: $CONTROLLER_BIN is older than Controller/resource sources; rebuild before using this script as evidence" >&2
    exit 1
fi
if find "$REPO_ROOT/edgion-tests/src" -type f -newer "$TEST_SERVER_BIN" -print -quit | grep -q .; then
    echo "ERROR: $TEST_SERVER_BIN is older than integration-test sources; rebuild before using this script as evidence" >&2
    exit 1
fi

WORK_BASE="${REPO_ROOT}/tmp/integration_testing"
mkdir -p "$WORK_BASE"
WORK_DIR="$(mktemp -d "${WORK_BASE}/pp-policy-lifecycle.XXXXXX")"
CASE_DIR=""
CTRL_PID=""
GW_PID=""
TS_PID=""
KEEP_WORK=1
TEST_ADMIN_TOKEN="pp-lifecycle-local-test"

cleanup_processes() {
    local pid
    for pid in "$GW_PID" "$CTRL_PID" "$TS_PID"; do
        [ -n "$pid" ] && kill "$pid" 2>/dev/null || true
    done
    sleep 1
    for pid in "$GW_PID" "$CTRL_PID" "$TS_PID"; do
        [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null || true
    done
    CTRL_PID=""; GW_PID=""; TS_PID=""
}
cleanup() {
    cleanup_processes
    if [ "$KEEP_WORK" -eq 0 ]; then rm -rf "$WORK_DIR"; else echo "INFO: kept $WORK_DIR" >&2; fi
}
trap cleanup EXIT

mkdir -p "$WORK_DIR/logs" "$WORK_DIR/config"
ln -s "$REPO_ROOT/config/crd" "$WORK_DIR/config/crd"
conf_sync_distribute_certs "$WORK_DIR"

wait_url() {
    local url="$1" pid="$2" want="$3" tries="${4:-100}" code i
    for i in $(seq 1 "$tries"); do
        code=$(curl --noproxy '*' -s -m 2 -o /dev/null -w '%{http_code}' "$url" 2>/dev/null || true)
        [ "$code" = "$want" ] && return 0
        kill -0 "$pid" 2>/dev/null || return 1
        sleep 0.1
    done
    return 1
}

wait_tcp() {
    local host="$1" port="$2" pid="$3" tries="${4:-600}" i
    for i in $(seq 1 "$tries"); do
        nc -z "$host" "$port" 2>/dev/null && return 0
        kill -0 "$pid" 2>/dev/null || return 1
        sleep 0.1
    done
    echo "ERROR: ${host}:${port} not accepting within timeout" >&2
    return 1
}

# /ready is cache-ready. Wait for the bound listener before testing changes
# so the first update cannot accidentally become the startup baseline.
wait_gateway_serving() {
    wait_url "http://127.0.0.1:${GW_PROBE_PORT}/ready" "$GW_PID" 200 600 || {
        tail -80 "$WORK_DIR/logs/gateway.log" >&2
        return 1
    }
    wait_tcp "${1:-127.0.0.1}" "$LISTENER_PORT" "$GW_PID" 600 || {
        echo "ERROR: listener ${LISTENER_PORT} not bound after /ready" >&2
        tail -80 "$WORK_DIR/logs/gateway.log" >&2
        return 1
    }
}

# Some container runtimes expose a billion possible descriptors. Limit only
# lsof's own descriptor scan, never the processes whose sockets we verify.
inspect_sockets() (
    local limit
    limit=$(ulimit -Sn)
    if [[ "$limit" == unlimited || "$limit" -gt 65536 ]]; then
        ulimit -Sn 65536 || return 1
    fi
    exec lsof "$@"
)

start_test_server() {
    local ports="${TEST_SERVER_PORT}${1:+,$1}" port
    for port in "$TEST_SERVER_PORT" "$@"; do
        if inspect_sockets -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1; then
            echo "ERROR: test_server port $port already in use" >&2
            return 1
        fi
    done
    "$TEST_SERVER_BIN" --http-ports "$ports" --log-level info \
        > "$WORK_DIR/logs/test_server.log" 2>&1 &
    TS_PID=$!
    wait_url "http://127.0.0.1:${TEST_SERVER_PORT}/health" "$TS_PID" 200 300 || {
        tail -80 "$WORK_DIR/logs/test_server.log" >&2
        return 1
    }
}

write_controller_config() {
    cat > "$WORK_DIR/config/controller.yaml" <<EOF
work_dir: "$WORK_DIR"
server:
  grpc_listen: "127.0.0.1:${CTRL_GRPC_PORT}"
  admin_listen: "127.0.0.1:${CTRL_ADMIN_PORT}"
  probe_listen: "127.0.0.1:${CTRL_PROBE_PORT}"
  metrics_listen: "127.0.0.1:${CTRL_METRICS_PORT}"
logging:
  log_dir: "$WORK_DIR/logs"
  log_prefix: edgion-controller
  log_level: info
  json_format: false
  console: false
conf_center:
  type: file_system
  controller_name: edgion.io/gateway-controller
  conf_dir: "$CASE_DIR"
conf_sync:
  no_sync_kinds: [ReferenceGrant, Secret]
  default_capacity: 200
EOF
    conf_sync_security_block server >> "$WORK_DIR/config/controller.yaml"
}

start_controller() {
    if nc -z 127.0.0.1 "$CTRL_METRICS_PORT" 2>/dev/null; then
        echo "ERROR: controller metrics port ${CTRL_METRICS_PORT} is already in use" >&2
        return 1
    fi
    "$CONTROLLER_BIN" -c "$WORK_DIR/config/controller.yaml" --work-dir "$WORK_DIR" \
        > "$WORK_DIR/logs/controller.log" 2>&1 &
    CTRL_PID=$!
    wait_url "http://127.0.0.1:${CTRL_PROBE_PORT}/ready" "$CTRL_PID" 200 600 || {
        tail -80 "$WORK_DIR/logs/controller.log" >&2; return 1;
    }
    wait_url "http://127.0.0.1:${CTRL_METRICS_PORT}/metrics" "$CTRL_PID" 200 300 || {
        tail -80 "$WORK_DIR/logs/controller.log" >&2; return 1;
    }
}

write_gateway_config() {
    cat > "$WORK_DIR/gateway.yaml" <<EOF
work_dir: "."
logging:
  log_dir: "$WORK_DIR/logs"
  console: true
metrics:
  listen: "127.0.0.1:${GW_METRICS_PORT}"
EOF
    conf_sync_security_block client >> "$WORK_DIR/gateway.yaml"
}

launch_gateway() {
    : > "$WORK_DIR/logs/gateway.log"
    EDGION_GATEWAY_ADMIN_TOKEN="$TEST_ADMIN_TOKEN" EDGION_ALLOW_INTEGRATION_TESTING_MODE=1 "$GATEWAY_BIN" \
        -c "$WORK_DIR/gateway.yaml" --work-dir "$WORK_DIR" \
        --server-addr "https://127.0.0.1:${CTRL_GRPC_PORT}" --integration-testing-mode "$@" \
        --admin-listen "127.0.0.1:${GW_ADMIN_PORT}" --probe-listen "127.0.0.1:${GW_PROBE_PORT}" \
        > "$WORK_DIR/logs/gateway.log" 2>&1 &
    GW_PID=$!
}

condition_field() {
    local file="$1" want="$2" field="$3"
    [ -f "$file" ] || return 1
    awk -v want="$want" -v field="$field" '
      /^- / { reason=""; status="" }
      /^[[:space:]]*reason:/ { reason=$2; gsub(/["'\'' ]/, "", reason) }
      /^[[:space:]]*status:/ { status=$2; gsub(/["'\'' ]/, "", status) }
      /^[[:space:]]*type:/ {
        type=$2; gsub(/["'\'' ]/, "", type)
        if (type==want) { if (field=="reason") print reason; else print status; exit }
      }
    ' "$file"
}

wait_condition() {
    local file="$1" type="$2" status="$3" reason="$4" i got_status got_reason
    for i in $(seq 1 300); do
        got_status=$(condition_field "$file" "$type" status 2>/dev/null || true)
        got_reason=$(condition_field "$file" "$type" reason 2>/dev/null || true)
        if [ "$got_status" = "$status" ] && { [ -z "$reason" ] || [ "$got_reason" = "$reason" ]; }; then
            return 0
        fi
        sleep 0.1
    done
    echo "ERROR: $file $type expected $status/$reason, got $got_status/$got_reason" >&2
    return 1
}

new_case() {
    cleanup_processes
    CASE_DIR="$WORK_DIR/case-$1"
    mkdir -p "$CASE_DIR"
    write_controller_config
    cat > "$CASE_DIR/GatewayClass__edgion.yaml" <<'EOF'
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata: {name: edgion}
spec: {controllerName: edgion.io/gateway-controller}
EOF
}

write_ecd() {
    local namespace="$1" name="$2" visibility="$3" mode="$4"
    cat > "$CASE_DIR/EdgionConfigData_${namespace}_${name}.yaml" <<EOF
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata: {name: $name, namespace: $namespace}
spec:
  enable: true
  visibility: $visibility
  data:
    type: ProxyProtocolTrust
    config: {mode: $mode}
EOF
}

write_ecd_trusted() {
    local namespace="$1" name="$2" visibility="$3" output="$4"
    cat > "$output" <<EOF
apiVersion: edgion.io/v1
kind: EdgionConfigData
metadata: {name: $name, namespace: $namespace}
spec:
  enable: true
  visibility: $visibility
  data:
    type: ProxyProtocolTrust
    config: {mode: trustedSources, trustedCidrs: [127.0.0.1/32]}
EOF
}

write_ref_gateway() {
    local name="$1" target="$2" target_ns="$3" port="$4" protocol="${5:-TCP}" uid="${6:-}"
    cat > "$CASE_DIR/Gateway_edge_${name}.yaml" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: $name
  namespace: edge
${uid:+  uid: $uid}
  annotations:
    edgion.io/inbound-proxy-protocol: '{"source":"resourceRef","resourceRef":{"name":"$target","namespace":"$target_ns"}}'
spec:
  gatewayClassName: edgion
  listeners: [{name: tcp, protocol: $protocol, port: $port}]
EOF
}

write_inline_gateway() {
    local name="$1" json="$2" port="$3" protocol="${4:-TCP}"
    cat > "$CASE_DIR/Gateway_edge_${name}.yaml" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: $name
  namespace: edge
  annotations:
    edgion.io/inbound-proxy-protocol: '$json'
spec:
  gatewayClassName: edgion
  listeners: [{name: tcp, protocol: $protocol, port: $port}]
EOF
}

write_echo_backend() {
    local name="$1" port="$2"
    cat > "$CASE_DIR/Service_edge_${name}.yaml" <<EOF
apiVersion: v1
kind: Service
metadata: {name: $name, namespace: edge}
spec:
  ports: [{name: http, port: $port, targetPort: $port, protocol: TCP}]
EOF
    cat > "$CASE_DIR/EndpointSlice_edge_${name}.yaml" <<EOF
apiVersion: discovery.k8s.io/v1
kind: EndpointSlice
metadata:
  name: $name
  namespace: edge
  labels: {kubernetes.io/service-name: $name}
addressType: IPv4
ports: [{name: http, port: $port, protocol: TCP}]
endpoints:
  - addresses: ["127.0.0.1"]
    conditions: {ready: true}
EOF
}

write_http_route_resources() {
    local parents="[{name: $1, namespace: edge}]"
    if [ "$#" -eq 2 ]; then
        parents="[{name: $1, namespace: edge}, {name: $2, namespace: edge}]"
    fi
    write_echo_backend echo "$TEST_SERVER_PORT"
    cat > "$CASE_DIR/HTTPRoute_edge_echo.yaml" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata: {name: echo, namespace: edge}
spec:
  parentRefs: $parents
  rules:
    - matches: [{path: {type: PathPrefix, value: /}}]
      backendRefs: [{name: echo, port: $TEST_SERVER_PORT}]
EOF
}

write_healthy_gateway() {
    cat > "$CASE_DIR/Gateway_edge_healthy.yaml" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: {name: healthy, namespace: edge}
spec:
  gatewayClassName: edgion
  listeners: [{name: http, protocol: HTTP, port: $HEALTHY_LISTENER_PORT}]
EOF
}

assert_healthy_serving() {
    local url="${1:-http://127.0.0.1:${HEALTHY_LISTENER_PORT}/headers}"
    kill -0 "$GW_PID"
    wait_url "http://127.0.0.1:${GW_PROBE_PORT}/ready" "$GW_PID" 200
    wait_url "$url" "$GW_PID" 200 || { echo "ERROR: healthy listener stopped serving $url" >&2; return 1; }
}

assert_listener_unbound() {
    if nc -z 127.0.0.1 "$LISTENER_PORT" 2>/dev/null; then
        echo "ERROR: startup-skipped listener $LISTENER_PORT is bound" >&2; return 1
    fi
}

expect_startup_isolation() {
    local code="$1"
    launch_gateway
    assert_healthy_serving
    assert_listener_unbound
    grep -Eq "$code" "$WORK_DIR/logs/gateway.log" || {
        tail -80 "$WORK_DIR/logs/gateway.log" >&2; return 1;
    }
    if grep -Eq 'trustedCidrs|"source"[[:space:]]*:|\\"source\\"[[:space:]]*:' \
        "$WORK_DIR/logs/gateway.log"; then
        echo "ERROR: raw policy leaked into startup diagnostic" >&2; return 1
    fi
}

test_reference_matrix() {
    new_case refs
    write_ecd trust cluster Cluster required
    write_ecd trust namespace Namespace required
    write_ecd trust exact Namespace required
    write_ecd trust wrong-group Namespace required
    write_ecd trust wrong-kind Namespace required
    write_ecd trust wrong-name Namespace required
    write_ref_gateway cluster-ok cluster trust 58631
    write_ref_gateway namespace-denied namespace trust 58632
    write_ref_gateway exact-ok exact trust 58633
    write_ref_gateway wrong-group wrong-group trust 58634
    write_ref_gateway wrong-kind wrong-kind trust 58635
    write_ref_gateway wrong-name wrong-name trust 58636
    cat > "$CASE_DIR/ReferenceGrant_trust_exact.yaml" <<'EOF'
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata: {name: exact, namespace: trust}
spec:
  from:
    - {group: gateway.networking.k8s.io, kind: Gateway, namespace: edge}
  to:
    - {group: edgion.io, kind: EdgionConfigData, name: exact}
EOF
    cat > "$CASE_DIR/ReferenceGrant_trust_wrong-group.yaml" <<'EOF'
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata: {name: wrong-group, namespace: trust}
spec:
  from:
    - {group: edgion.io, kind: Gateway, namespace: edge}
  to:
    - {group: edgion.io, kind: EdgionConfigData, name: wrong-group}
EOF
    cat > "$CASE_DIR/ReferenceGrant_trust_wrong-kind.yaml" <<'EOF'
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata: {name: wrong-kind, namespace: trust}
spec:
  from:
    - {group: gateway.networking.k8s.io, kind: HTTPRoute, namespace: edge}
  to:
    - {group: edgion.io, kind: EdgionConfigData, name: wrong-kind}
EOF
    cat > "$CASE_DIR/ReferenceGrant_trust_wrong-name.yaml" <<'EOF'
apiVersion: gateway.networking.k8s.io/v1
kind: ReferenceGrant
metadata: {name: wrong-name, namespace: trust}
spec:
  from:
    - {group: gateway.networking.k8s.io, kind: Gateway, namespace: edge}
  to:
    - {group: edgion.io, kind: EdgionConfigData, name: another-name}
EOF
    start_controller
    wait_condition "$CASE_DIR/Gateway_edge_cluster-ok.yaml.status" ResolvedRefs True ResolvedRefs
    wait_condition "$CASE_DIR/Gateway_edge_exact-ok.yaml.status" ResolvedRefs True ResolvedRefs
    for name in namespace-denied wrong-group wrong-kind wrong-name; do
        wait_condition "$CASE_DIR/Gateway_edge_${name}.yaml.status" ResolvedRefs False RefNotPermitted
    done
}

run_invalid_case() {
    local name="$1" expected_status="$2" expected_reason="$3" diagnostic="$4"
    new_case "$name"
    start_test_server
    write_healthy_gateway
    write_http_route_resources healthy
    case "$name" in
        malformed) write_inline_gateway "$name" '{' "$LISTENER_PORT" ;;
        empty) write_inline_gateway "$name" '{"source":"inline","config":{"mode":"trustedSources","trustedCidrs":[]}}' "$LISTENER_PORT" ;;
        match-all) write_inline_gateway "$name" '{"source":"inline","config":{"mode":"trustedSources","trustedCidrs":["0.0.0.0/0"]}}' "$LISTENER_PORT" ;;
        missing) write_ref_gateway "$name" absent edge "$LISTENER_PORT" ;;
        denied)
            write_ecd trust denied Namespace required
            write_ref_gateway "$name" denied trust "$LISTENER_PORT"
            ;;
        shared)
            write_inline_gateway shared-required '{"source":"inline","config":{"mode":"required"}}' "$LISTENER_PORT"
            write_inline_gateway shared-trusted '{"source":"inline","config":{"mode":"trustedSources","trustedCidrs":["127.0.0.1"]}}' "$LISTENER_PORT"
            ;;
    esac
    start_controller
    if [ "$name" = shared ]; then
        wait_condition "$CASE_DIR/Gateway_edge_shared-required.yaml.status" Conflicted True ProxyProtocolPolicyConflict
    else
        wait_condition "$CASE_DIR/Gateway_edge_${name}.yaml.status" "$expected_status" False "$expected_reason"
    fi
    expect_startup_isolation "$diagnostic"
}

send_required_request() {
    python3 - "$LISTENER_PORT" "${1:-/headers}" "${2:-127.0.0.1}" "${3:-test}" <<'PY'
import socket, sys
port=int(sys.argv[1]); s=socket.create_connection((sys.argv[3], port), 2)
s.sendall(f"PROXY TCP4 203.0.113.9 127.0.0.1 40000 {port}\r\nGET {sys.argv[2]} HTTP/1.1\r\nHost: {sys.argv[4]}\r\nConnection: close\r\n\r\n".encode())
s.settimeout(2)
chunks=[]
try:
    while True:
        data=s.recv(65536)
        if not data: break
        chunks.append(data)
except Exception: pass
s.close(); print(b"".join(chunks).decode("latin1", "replace"))
PY
}

send_plain_request() {
    local source_ip="${1:-127.0.0.1}"
    python3 - "$LISTENER_PORT" "$source_ip" <<'PY'
import socket, sys
port, source_ip = int(sys.argv[1]), sys.argv[2]
s=socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.settimeout(2)
try:
    s.bind((source_ip, 0))
    s.connect(("127.0.0.1", port))
except OSError as exc:
    print(f"ERROR: cannot establish probe from explicit source {source_ip}: {exc}", file=sys.stderr)
    s.close()
    raise SystemExit(2)
s.sendall(b"GET /headers HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
s.settimeout(2)
chunks=[]
try:
    while True:
        data=s.recv(65536)
        if not data: break
        chunks.append(data)
except Exception: pass
s.close(); print(b"".join(chunks).decode("latin1", "replace"))
PY
}

send_trusted_proxy_request() {
    local version="$1"
    python3 - "$LISTENER_PORT" "$version" <<'PY'
import socket, struct, sys
port, version = int(sys.argv[1]), sys.argv[2]
advertised = "203.0.113.9"
request = b"GET /headers HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n"
if version == "v1":
    prefix = f"PROXY TCP4 {advertised} 127.0.0.1 40000 {port}\r\n".encode()
elif version == "v2":
    addresses = (
        socket.inet_aton(advertised)
        + socket.inet_aton("127.0.0.1")
        + struct.pack("!HH", 40000, port)
    )
    prefix = (
        b"\r\n\r\n\x00\r\nQUIT\n"
        + bytes((0x21, 0x11))
        + struct.pack("!H", len(addresses))
        + addresses
    )
else:
    print(f"ERROR: unsupported PROXY probe version {version}", file=sys.stderr)
    raise SystemExit(2)
s=socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.settimeout(2)
try:
    s.bind(("127.0.0.1", 0))
    s.connect(("127.0.0.1", port))
except OSError as exc:
    print(f"ERROR: cannot establish trusted {version} probe from 127.0.0.1: {exc}", file=sys.stderr)
    s.close()
    raise SystemExit(2)
s.sendall(prefix + request)
chunks=[]
try:
    while True:
        data=s.recv(65536)
        if not data: break
        chunks.append(data)
except socket.timeout:
    pass
s.close(); print(b"".join(chunks).decode("latin1", "replace"))
PY
}

assert_http_200_with_identity() {
    local response="$1" identity="$2" label="$3" status_line
    status_line=$(printf '%s' "$response" | sed -n '1{s/\r$//;p;}')
    case "$status_line" in
        "HTTP/1.0 200"*|"HTTP/1.1 200"*) ;;
        *) echo "ERROR: $label expected HTTP 200 from /headers, got '$status_line'" >&2; return 1 ;;
    esac
    case "$response" in
        *"$identity"*) ;;
        *) echo "ERROR: $label response did not contain client identity $identity" >&2; return 1 ;;
    esac
}

assert_required_policy() {
    local response plain
    response=$(send_required_request)
    assert_http_200_with_identity "$response" 203.0.113.9 "required PROXY request"
    plain=$(send_plain_request)
    case "$plain" in
        HTTP/*) echo "ERROR: required policy served a plain request without a PROXY header" >&2; return 1 ;;
        *) kill -0 "$GW_PID" 2>/dev/null || { echo "ERROR: Gateway exited during required plain-request rejection proof" >&2; return 1; } ;;
    esac
}

assert_trusted_sources_policy() {
    local version response plain untrusted_ip
    for version in v1 v2; do
        if ! response=$(send_trusted_proxy_request "$version"); then
            echo "ERROR: trustedSources topology could not prove trusted $version input" >&2
            return 1
        fi
        assert_http_200_with_identity "$response" 203.0.113.9 \
            "trustedSources trusted $version PROXY request"
    done
    # Linux provides 127/8; macOS may only configure 127.0.0.1 on lo0.
    # Choose a bindable local address outside the exact trusted /32.
    untrusted_ip=$(python3 - <<'PY'
import socket
candidates = ["127.0.0.2"]
try:
    candidates.extend(socket.gethostbyname_ex(socket.gethostname())[2])
except socket.gaierror:
    pass
for ip in candidates:
    if ip == "127.0.0.1":
        continue
    with socket.socket() as sock:
        try:
            sock.bind((ip, 0))
        except OSError:
            continue
        print(ip)
        break
else:
    raise SystemExit("ERROR: no local IPv4 source outside the trusted /32")
PY
    )
    if ! plain=$(send_plain_request "$untrusted_ip"); then
        echo "ERROR: trustedSources topology cannot prove a source outside 127.0.0.1/32" >&2
        return 1
    fi
    assert_http_200_with_identity "$plain" "$untrusted_ip" \
        "trustedSources untrusted direct request"
    case "$plain" in
        *203.0.113.9*)
            echo "ERROR: untrusted direct request acquired the advertised PROXY identity" >&2
            return 1
            ;;
    esac
}

wait_runtime_blocked() {
    wait_gateway_policy_state invalid
    wait_listener_closed
    assert_healthy_serving "$@"
}

wait_listener_closed() {
    # A TCP connection is still accepted by the kernel. The admission filter
    # closes it without waiting for the first byte of a PROXY header.
    python3 - "$LISTENER_PORT" <<'PY'
import socket, sys, time
port = int(sys.argv[1])
deadline = time.monotonic() + 30
while time.monotonic() < deadline:
    with socket.create_connection(("127.0.0.1", port), 2) as sock:
        sock.settimeout(0.3)
        try:
            if not sock.recv(1):
                break
        except ConnectionResetError:
            break
        except socket.timeout:
            pass
    time.sleep(0.1)
else:
    raise SystemExit("ERROR: bound listener kept accepting new connections")
PY
}

wait_gateway_policy_state() {
    # This confirms config receipt. The listener handler can still be waiting for debounce.
    local expected="$1" i
    for i in $(seq 1 300); do
        if curl -fsS -m 1 -H "Authorization: Bearer $TEST_ADMIN_TOKEN" \
            "http://127.0.0.1:${GW_ADMIN_PORT}/configclient/Gateway?namespace=edge&name=runtime" \
            | python3 -c 'import json,sys; sys.exit(json.load(sys.stdin)["data"]["spec"]["resolvedInboundProxyProtocol"]["state"] != sys.argv[1])' "$expected"; then
            return 0
        fi
        kill -0 "$GW_PID" || return 1
        sleep 0.1
    done
    echo "ERROR: Gateway did not receive PROXY policy state $expected" >&2
    return 1
}

wait_trusted_forwarding() {
    local deadline=$((SECONDS + 30)) response
    while (( SECONDS < deadline )); do
        if response=$(send_trusted_proxy_request v1 2>/dev/null) &&
            assert_http_200_with_identity "$response" 203.0.113.9 "repaired listener" 2>/dev/null; then
            return 0
        fi
        kill -0 "$GW_PID" || return 1
        sleep 0.1
    done
    echo "ERROR: repaired listener did not resume trusted PROXY forwarding" >&2
    return 1
}

wait_store_count() {
    local store="$1" field="$2" expected="$3" deadline=$((SECONDS + 30))
    while (( SECONDS < deadline )); do
        if curl -fsS -m 1 -H "Authorization: Bearer $TEST_ADMIN_TOKEN" \
            "http://127.0.0.1:${GW_ADMIN_PORT}/api/v1/debug/store-stats" \
            | python3 -c 'import json,sys; sys.exit(json.load(sys.stdin)["data"][sys.argv[1]][sys.argv[2]] != int(sys.argv[3]))' "$store" "$field" "$expected"; then
            return 0
        fi
        kill -0 "$GW_PID" || return 1
        sleep 0.1
    done
    echo "ERROR: Gateway handler did not publish $store.$field=$expected" >&2
    return 1
}

stop_gateway() {
    kill -INT "$GW_PID"
    wait "$GW_PID"
    GW_PID=""
}

probe_listener_http() {
    python3 - "$LISTENER_PORT" <<'PY'
import socket, sys
port = int(sys.argv[1])
sock = socket.socket()
sock.settimeout(0.3)
try:
    sock.connect(("127.0.0.1", port))
    sock.sendall(b"GET /headers HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
    data = sock.recv(64)
except Exception:
    data = b""
sock.close()
sys.exit(0 if data.startswith(b"HTTP/") else 1)
PY
}

wait_runtime_fatal() {
    local saw_unready=0 saw_reject=0 i code rc=0
    # Short I/O timeouts are load-bearing: a 2s PROXY probe can span the entire
    # FastShutdown window and miss both the readiness flip and the accept-filter
    # rejection even though the process did trip ListenerPolicyTransition.
    # FastShutdown makes /ready unreachable (curl 000) rather than returning 503
    # while the process is still draining; both mean the probe stopped succeeding.
    for i in $(seq 1 400); do
        code=$(curl -s -m 0.3 -o /dev/null -w '%{http_code}' \
            "http://127.0.0.1:${GW_PROBE_PORT}/ready" 2>/dev/null || true)
        if [ "$code" != 200 ]; then
            saw_unready=1
        fi
        if ! kill -0 "$GW_PID" 2>/dev/null; then
            break
        fi
        if ! probe_listener_http; then
            saw_reject=1
        fi
        sleep 0.05
    done
    kill -0 "$GW_PID" 2>/dev/null && { echo "ERROR: Gateway did not exit after policy transition" >&2; return 1; }
    wait "$GW_PID" || rc=$?
    [ "$rc" -ne 0 ] || { echo "ERROR: runtime policy fatal exited zero" >&2; return 1; }
    grep -Eq 'ListenerPolicyTransition|stopping the gateway' \
        "$WORK_DIR/logs/gateway.log" "$WORK_DIR/logs/edgion-gateway.log" || {
        echo "ERROR: runtime fatal log was not observed" >&2
        tail -80 "$WORK_DIR/logs/gateway.log" >&2
        return 1
    }
    [ "$saw_unready" -eq 1 ] || { echo "ERROR: readiness did not stop succeeding after policy transition" >&2; return 1; }
    [ "$saw_reject" -eq 1 ] || { echo "ERROR: new TCP rejection was not observed" >&2; return 1; }
    GW_PID=""
}

test_bound_policy_updates() {
    new_case runtime-inline
    start_test_server
    write_healthy_gateway
    write_http_route_resources runtime healthy
    local file="$CASE_DIR/Gateway_edge_runtime.yaml"
    cat > "$file" <<EOF
{
  "apiVersion": "gateway.networking.k8s.io/v1",
  "kind": "Gateway",
  "metadata": {"name": "runtime", "namespace": "edge"},
  "spec": {
    "gatewayClassName": "edgion",
    "listeners": [{"name": "tcp", "protocol": "HTTP", "port": $LISTENER_PORT}]
  }
}
EOF
    start_controller; launch_gateway
    wait_gateway_serving
    assert_healthy_serving
    python3 - "$file" "$GW_PID" "$LISTENER_PORT" "$HEALTHY_LISTENER_PORT" <<'PY'
import http.client
import json
import os
import socket
import struct
import sys
import time
from pathlib import Path

path = Path(sys.argv[1])
pid, port, healthy = map(int, sys.argv[2:])
gateway = json.loads(path.read_text())
peer, advertised = "127.0.0.1", "203.0.113.9"
addresses = socket.inet_aton(advertised) + socket.inet_aton(peer) + struct.pack("!HH", 40000, port)
v1 = f"PROXY TCP4 {advertised} {peer} 40000 {port}\r\n".encode()
v2 = b"\r\n\r\n\0\r\nQUIT\n\x21\x11" + struct.pack("!H", len(addresses)) + addresses
request = b"GET /headers HTTP/1.1\r\nHost: test\r\n\r\n"

def identity(sock, prefix=b""):
    sock.sendall(prefix + request)
    with http.client.HTTPResponse(sock) as response:
        response.begin()
        if response.status == 400:
            return "http-400"  # A skipped PROXY header reached the HTTP parser.
        body = response.read()
        if response.status == 200:
            return json.loads(body)["headers"]["x-forwarded-for"]
        raise AssertionError(f"unexpected response {response.status}: {body[:100]!r}")

def probe(endpoint, prefix, expect_handshake_close=False):
    with socket.create_connection((peer, endpoint), 2) as sock:
        if expect_handshake_close:
            try:
                sock.sendall(request)
                return "response-bytes" if sock.recv(1) else "closed"
            except (ConnectionResetError, BrokenPipeError):
                return "closed"
        try:
            return identity(sock, prefix)
        except (http.client.RemoteDisconnected, ConnectionResetError, BrokenPipeError):
            return "closed"

def expect(mode, cidrs=()):
    trusts_peer = mode == "required" or f"{peer}/32" in cidrs
    framed = {advertised} if trusts_peer else {"http-400", "closed"}
    expected = ({"closed"} if mode == "required" else {peer}, framed, framed)
    deadline = time.monotonic() + 30
    while True:
        os.kill(pid, 0)
        if probe(healthy, b"") != peer:
            raise AssertionError("independent listener lost service")
        observed = (probe(port, b"", mode == "required"), probe(port, v1), probe(port, v2))
        if all(result in allowed for result, allowed in zip(observed, expected)):
            return
        if time.monotonic() >= deadline:
            raise AssertionError(f"{mode} {cidrs}: plain/v1/v2 {observed}, expected {expected}")
        time.sleep(0.1)

def update(mode, cidrs=()):
    annotations = gateway["metadata"].setdefault("annotations", {})
    key = "edgion.io/inbound-proxy-protocol"
    if mode == "disabled":
        del annotations[key]
    else:
        config = {"mode": mode}
        if mode == "trustedSources":
            config["trustedCidrs"] = cidrs
        annotations[key] = json.dumps({"source": "inline", "config": config})
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(gateway))
    tmp.replace(path)
    expect(mode, cidrs)

trusted = ("192.0.2.0/24", f"{peer}/32")
expect("disabled")
update("required")
update("trustedSources", trusted)
with socket.create_connection((peer, port), 2) as established:
    if identity(established, v1) != advertised:
        raise AssertionError("established connection did not report the advertised address")
    update("trustedSources", ("192.0.2.0/24",))
    if identity(established) != advertised:
        raise AssertionError("revocation changed an established connection")
    update("trustedSources", trusted)
update("disabled")
update("trustedSources", trusted)
update("required")
update("disabled")
PY
    # A new required listener needs a real bind and still uses the topology guard.
    write_inline_gateway added '{"source":"inline","config":{"mode":"required"}}' "$REPLACEMENT_PORT" HTTP
    wait_runtime_fatal
}

test_reference_updates() {
    new_case runtime-ref
    start_test_server
    write_healthy_gateway
    write_ecd edge runtime-policy Namespace required
    write_ref_gateway runtime runtime-policy edge "$LISTENER_PORT" HTTP
    write_http_route_resources runtime healthy
    start_controller; launch_gateway
    wait_gateway_serving
    assert_required_policy
    write_ecd_trusted edge runtime-policy Namespace "$CASE_DIR/runtime-policy.tmp"
    mv "$CASE_DIR/runtime-policy.tmp" "$CASE_DIR/EdgionConfigData_edge_runtime-policy.yaml"
    wait_url "http://127.0.0.1:${LISTENER_PORT}/headers" "$GW_PID" 200 300
    assert_trusted_sources_policy
    rm "$CASE_DIR/EdgionConfigData_edge_runtime-policy.yaml"
    wait_runtime_blocked
    write_ecd_trusted edge runtime-policy Namespace "$CASE_DIR/runtime-policy.tmp"
    mv "$CASE_DIR/runtime-policy.tmp" "$CASE_DIR/EdgionConfigData_edge_runtime-policy.yaml"
    wait_trusted_forwarding
    assert_trusted_sources_policy
    assert_healthy_serving

    rm "$CASE_DIR/EdgionConfigData_edge_runtime-policy.yaml"
    wait_runtime_blocked
    stop_gateway
    expect_startup_isolation 'ReferenceNotFound'
    # Only the healthy listener is eligible until this same process applies the repair.
    wait_store_count listener_gateway_info listener_count 1
    write_ecd edge runtime-policy Namespace required
    wait_store_count listener_gateway_info listener_count 2
    assert_listener_unbound
    assert_healthy_serving
    stop_gateway
    launch_gateway; wait_gateway_serving
    assert_required_policy
}

write_runtime_tcp_route() {
    cat > "$CASE_DIR/route.tmp" <<EOF
apiVersion: gateway.networking.k8s.io/v1alpha2
kind: TCPRoute
metadata: {name: tcp, namespace: edge}
spec:
  parentRefs: [{name: runtime, sectionName: tcp}]
  rules: [{backendRefs: [{name: $1, port: $2}]}]
EOF
    mv "$CASE_DIR/route.tmp" "$CASE_DIR/TCPRoute_edge_tcp.yaml"
}

wait_tcp_backend() {
    local port="$1" response i
    for i in $(seq 1 100); do
        if response=$(send_required_request /echo 2>/dev/null) && [[ "$response" == "HTTP/1.1 200"* ]] \
            && grep -Fxq "Server: 0.0.0.0:$port" <<< "$response"; then
            return 0
        fi
        kill -0 "$GW_PID" || return 1
        sleep 0.1
    done
    echo "ERROR: original TCP listener did not forward to backend port $port" >&2
    return 1
}

wait_tcp_routes_removed() {
    # Wait for the TCP manager to apply the deletion before repairing trust.
    local i
    for i in $(seq 1 300); do
        if curl -fsS -m 1 -H "Authorization: Bearer $TEST_ADMIN_TOKEN" \
            "http://127.0.0.1:${GW_ADMIN_PORT}/api/v1/debug/store-stats" \
            | python3 -c 'import json,sys; s=json.load(sys.stdin)["data"]["tcp_routes"]; sys.exit(s["route_cache"] != 0 or s["total_routes_in_tables"] != 0)'; then
            return 0
        fi
        kill -0 "$GW_PID" || return 1
        sleep 0.1
    done
    echo "ERROR: last TCP route was not withdrawn" >&2
    return 1
}

test_tcp_route_recovery() {
    new_case runtime-tcp
    start_test_server "$REPLACEMENT_PORT"
    write_healthy_gateway
    write_http_route_resources healthy
    write_echo_backend replacement "$REPLACEMENT_PORT"
    write_ecd edge runtime-policy Namespace required
    write_ref_gateway runtime runtime-policy edge "$LISTENER_PORT" TCP 9f28294e-772c-4f01-87fc-4907ee5a5077
    write_runtime_tcp_route echo "$TEST_SERVER_PORT"
    start_controller; launch_gateway
    wait_gateway_serving
    wait_tcp_backend "$TEST_SERVER_PORT"

    rm "$CASE_DIR/EdgionConfigData_edge_runtime-policy.yaml"
    wait_runtime_blocked
    rm "$CASE_DIR/TCPRoute_edge_tcp.yaml"
    wait_tcp_routes_removed
    write_ecd edge runtime-policy Namespace required
    wait_gateway_policy_state ready
    write_runtime_tcp_route replacement "$REPLACEMENT_PORT"
    wait_tcp_backend "$REPLACEMENT_PORT"
    assert_healthy_serving
}

test_bound_wildcard_withdrawal_after_removal() {
    local url="http://127.0.0.1:${LISTENER_PORT}/headers"
    local healthy_url="http://[::1]:${HEALTHY_LISTENER_PORT}/headers"
    local redirect="$1" initial=200 restored=404
    if [ "$redirect" = true ]; then initial=301; restored=301; fi
    new_case "retained-wildcard-$redirect"
    start_test_server
    write_healthy_gateway
    write_http_route_resources healthy original
    cat > "$CASE_DIR/Gateway_edge_original.yaml" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: original
  namespace: edge
  annotations:
    edgion.io/local-bind-ip: "0.0.0.0"
    edgion.io/http-to-https-redirect: "$redirect"
spec:
  gatewayClassName: edgion
  listeners: [{name: http, protocol: HTTP, port: $LISTENER_PORT}]
EOF
    start_controller
    launch_gateway --bind-ip ::1
    wait_gateway_serving
    wait_url "$url" "$GW_PID" "$initial"
    inspect_sockets -nP -a -p "$GW_PID" -i4TCP:"$LISTENER_PORT" -sTCP:LISTEN -Fn | grep -Fx "n*:$LISTENER_PORT"
    assert_healthy_serving "$healthy_url"

    # Disabled policy permits removal without a restart.
    rm "$CASE_DIR/Gateway_edge_original.yaml"
    wait_store_count gateway_config gateways 1
    # The replacement inherits ::1 while the original socket remains IPv4.
    cat > "$CASE_DIR/replacement.tmp" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: replacement
  namespace: edge
  annotations: {edgion.io/http-to-https-redirect: "$redirect"}
spec:
  gatewayClassName: edgion
  listeners: [{name: http, protocol: HTTP, port: $LISTENER_PORT}]
EOF
    mv "$CASE_DIR/replacement.tmp" "$CASE_DIR/Gateway_edge_replacement.yaml"
    wait_store_count gateway_config gateways 2
    if [ "$redirect" = false ]; then
        # Routed services reject the alias even after manager retirement.
        # Restore compatible admission without restoring a backend route.
        wait_listener_closed
        write_same_key_gateway replacement edgion 0.0.0.0 disabled
    fi
    wait_url "$url" "$GW_PID" "$restored"

    # In the redirect-only case no route manager was registered and the
    # blocked TCP key overlaps only the retained IPv4 wildcard endpoint.
    cat > "$CASE_DIR/runtime.tmp" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: runtime
  namespace: edge
  annotations:
    edgion.io/local-bind-ip: "127.0.0.1"
    edgion.io/inbound-proxy-protocol: '{"source":"resourceRef","resourceRef":{"name":"missing","namespace":"edge"}}'
spec:
  gatewayClassName: edgion
  listeners: [{name: tcp, protocol: TCP, port: $LISTENER_PORT}]
EOF
    mv "$CASE_DIR/runtime.tmp" "$CASE_DIR/Gateway_edge_runtime.yaml"
    wait_runtime_blocked "$healthy_url"
    rm "$CASE_DIR/Gateway_edge_runtime.yaml"
    wait_url "$url" "$GW_PID" "$restored"
}

test_skipped_wildcard_is_not_a_retained_socket() {
    # Both loopback families are available without adding a second IPv4 alias.
    local HEALTHY_LISTENER_PORT="$LISTENER_PORT" healthy_url="http://[::1]:${LISTENER_PORT}/headers"
    new_case skipped-wildcard
    start_test_server
    write_healthy_gateway
    write_http_route_resources healthy runtime
    write_ecd edge runtime-policy Namespace required
    cat > "$CASE_DIR/Gateway_edge_runtime.yaml" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: runtime
  namespace: edge
  annotations:
    edgion.io/local-bind-ip: "127.0.0.1"
    edgion.io/inbound-proxy-protocol: '{"source":"resourceRef","resourceRef":{"name":"runtime-policy","namespace":"edge"}}'
spec:
  gatewayClassName: edgion
  listeners: [{name: tcp, protocol: HTTP, port: $LISTENER_PORT}]
EOF
    write_same_key_gateway skipped missing 0.0.0.0 disabled
    start_controller
    launch_gateway --bind-ip ::1
    wait_gateway_serving
    assert_healthy_serving "$healthy_url"
    assert_required_policy
    grep -q 'GatewayClass not found, skipping Gateway' "$WORK_DIR/logs/gateway.log"
    rm "$CASE_DIR/Gateway_edge_skipped.yaml"
    wait_store_count gateway_config gateways 2
    rm "$CASE_DIR/EdgionConfigData_edge_runtime-policy.yaml"
    wait_runtime_blocked "$healthy_url"
}

write_same_key_gateway() {
    local name="$1" class="$2" bind_ip="$3" mode="$4"
    local policy='{"source":"inline","config":{"mode":"required"}}'
    {
        cat <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata:
  name: $name
  namespace: edge
EOF
        if [ -n "$bind_ip" ] || [ "$mode" = required ]; then
            echo '  annotations:'
            if [ -n "$bind_ip" ]; then echo "    edgion.io/local-bind-ip: '$bind_ip'"; fi
            if [ "$mode" = required ]; then echo "    edgion.io/inbound-proxy-protocol: '$policy'"; fi
        fi
        cat <<EOF
spec:
  gatewayClassName: $class
  listeners: [{name: http, hostname: $name.example.com, protocol: HTTP, port: $LISTENER_PORT}]
EOF
    } > "$CASE_DIR/gateway.tmp"
    mv "$CASE_DIR/gateway.tmp" "$CASE_DIR/Gateway_edge_${name}.yaml"
}

wait_retained_required() {
    local deadline=$((SECONDS + 30)) response
    while (( SECONDS < deadline )); do
        if response=$(send_required_request /headers ::1 retained.example.com 2>/dev/null) &&
            assert_http_200_with_identity "$response" 203.0.113.9 "retained listener" 2>/dev/null; then
            return 0
        fi
        kill -0 "$GW_PID" || return 1
        sleep 0.1
    done
    echo "ERROR: retained IPv6 listener did not forward the required PROXY request" >&2
    return 1
}

test_skipped_wildcard_policy_update() {
    local mode="$1" url="http://[::1]:${LISTENER_PORT}/headers"
    local healthy_url="http://[::1]:${HEALTHY_LISTENER_PORT}/headers" rc=0 status
    new_case "skipped-wildcard-$mode"
    start_test_server
    write_healthy_gateway
    write_http_route_resources retained healthy
    write_same_key_gateway retained edgion "" "$mode"
    write_same_key_gateway skipped missing 0.0.0.0 "$mode"
    start_controller
    launch_gateway --bind-ip ::1
    wait_gateway_serving ::1
    assert_healthy_serving "$healthy_url"
    wait_store_count gateway_config gateways 3
    grep -q 'GatewayClass not found, skipping Gateway' "$WORK_DIR/logs/gateway.log"
    if [ "$mode" = required ]; then
        wait_retained_required
    else
        curl --noproxy '*' -fsS -m 2 -H 'Host: retained.example.com' "$url" > /dev/null
    fi

    rm "$CASE_DIR/Gateway_edge_skipped.yaml"
    wait_store_count gateway_config gateways 2
    if [ "$mode" = disabled ]; then
        write_same_key_gateway retained edgion "" required
    fi
    wait_retained_required
    # A required listener closes the connected plain request before HTTP headers.
    status=$(curl --noproxy '*' -s -m 2 -H 'Host: retained.example.com' \
        -o /dev/null -w '%{http_code}' "$url") || rc=$?
    if [[ "$status" != 000 || ( "$rc" != 52 && "$rc" != 56 ) ]]; then
        echo "ERROR: expected plain request to close before HTTP, got HTTP $status (curl $rc)" >&2
        return 1
    fi
    assert_healthy_serving "$healthy_url"
}

test_unsupported_listener_diagnostic() {
    local i rc=0
    new_case unsupported-listener
    cat > "$CASE_DIR/Gateway_edge_custom.yaml" <<EOF
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: {name: custom, namespace: edge}
spec:
  gatewayClassName: edgion
  listeners:
    - {name: udp, protocol: UDP, port: $HEALTHY_LISTENER_PORT}
    - {name: custom, protocol: example.com/Custom, port: $LISTENER_PORT}
EOF
    start_controller
    RUST_LOG=info launch_gateway
    for i in $(seq 1 600); do
        kill -0 "$GW_PID" 2>/dev/null || break
        sleep 0.1
    done
    kill -0 "$GW_PID" 2>/dev/null && { echo "ERROR: Gateway did not exit for unsupported listener" >&2; return 1; }
    wait "$GW_PID" || rc=$?
    GW_PID=""
    [ "$rc" -ne 0 ] && grep -Fq 'Unsupported protocol: example.com/Custom' "$WORK_DIR/logs/gateway.log" || {
        tail -80 "$WORK_DIR/logs/gateway.log" >&2
        return 1
    }
    grep -Fq "Listener: name=udp, protocol=UDP, port=$HEALTHY_LISTENER_PORT" "$WORK_DIR/logs/gateway.log" || {
        echo "ERROR: Gateway did not report the UDP startup candidate" >&2
        return 1
    }
    if grep -Fq 'Adding UDP listener' "$WORK_DIR/logs/gateway.log"; then
        echo "ERROR: UDP listener started before unsupported protocol rejection" >&2
        return 1
    fi
}

write_gateway_config
test_unsupported_listener_diagnostic
test_bound_wildcard_withdrawal_after_removal false
test_bound_wildcard_withdrawal_after_removal true
test_skipped_wildcard_is_not_a_retained_socket
test_skipped_wildcard_policy_update disabled
test_skipped_wildcard_policy_update required
test_tcp_route_recovery
test_reference_matrix
run_invalid_case malformed Accepted InvalidProxyProtocolConfig 'MalformedJson'
run_invalid_case empty Accepted InvalidProxyProtocolConfig 'InvalidPolicy'
run_invalid_case match-all Accepted InvalidProxyProtocolConfig 'InvalidPolicy'
run_invalid_case missing ResolvedRefs InvalidProxyProtocolRef 'ReferenceNotFound'
run_invalid_case denied ResolvedRefs RefNotPermitted 'ReferenceNotPermitted'
run_invalid_case shared Conflicted ProxyProtocolPolicyConflict 'SharedListenerConflict|SharedListenerPolicyConflict'
test_bound_policy_updates
test_reference_updates
KEEP_WORK=0
echo "PASS: inbound PROXY protocol policy lifecycle"
