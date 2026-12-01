#!/usr/bin/env python3
"""Exercise live conf_sync leader handoff using the current build's isolated test image.

Requires an explicit Kubernetes context, installed Edgion/Gateway API CRDs, a
default storage class, and the standard isolated test image built by fast_build.sh.
Each mode owns its namespace, cluster RBAC and GatewayClass. The Gateway dials
one real ClusterIP through its service DNS. Only observations use port-forward.
"""

import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import http.client
import json
from pathlib import Path
import secrets
import signal
import subprocess
import tempfile
import time
from urllib.parse import urlsplit
import uuid

import yaml

from test_namespace_watch import port, wait_for


TEMPLATES = Path(__file__).resolve().parents[1] / "kubernetes/isolated"
API = "gateway.networking.k8s.io/v1"
LABEL = "edgion.io/test-run"
LEASE = "sync-leader"
ROUTE_PORT = 18080


class Scenario:
    def __init__(self, args, mode, stack):
        self.args, self.mode, self.stack = args, mode, stack
        self.name = "edgion-handoff-" + uuid.uuid4().hex[:12]
        self.token = secrets.token_urlsafe(32)
        self.command = ["kubectl", "--context", args.context, "--namespace", self.name]
        self.forwards = {}

    def kubectl(self, *args, obj=None):
        result = subprocess.run([*self.command, *args], text=True, capture_output=True,
                                input=json.dumps(obj) if obj is not None else None, timeout=150)
        if result.returncode:
            raise RuntimeError(f"kubectl {args[0]} failed: {result.stderr.strip()}")
        return result.stdout

    def get(self, kind, name):
        return json.loads(self.kubectl("get", kind, name, "-o", "json"))

    def create(self, obj, cluster_kind=None):
        result = json.loads(self.kubectl("create", "-f", "-", "-o", "json", obj=obj))
        if cluster_kind:
            self.stack.callback(self.cleanup_object, cluster_kind, result["metadata"]["uid"])

    def cleanup_object(self, kind, uid):
        resource = self.get(kind, self.name)
        metadata = resource["metadata"]
        if metadata["uid"] != uid or metadata["labels"].get(LABEL) != self.name:
            raise RuntimeError(f"Refusing to delete {kind}/{self.name} with changed ownership")
        self.kubectl("delete", kind, self.name, "--wait", "--timeout=120s")

    def template(self, filename):
        content = (TEMPLATES / filename).read_text()
        replacements = {"RUN_ID": self.name, "NAMESPACE": self.name, "GATEWAY_CLASS": self.name,
                        "RBAC_NAME": self.name, "ISOLATED_IMAGE": self.args.image,
                        "ISOLATED_PULL_POLICY": self.args.pull_policy, "LEASE_NAME": LEASE,
                        "TEST_SERVER_PORT": "30001", "PARAMETERS_REF": ""}
        for key, value in replacements.items():
            content = content.replace(f"__{key}__", value)
        return content

    def provision(self):
        self.create({"apiVersion": "v1", "kind": "Namespace",
                     "metadata": {"name": self.name, "labels": {LABEL: self.name}}}, "namespace")
        for obj in yaml.safe_load_all(self.template("proxy-foundation.template.yaml")):
            kind = obj["kind"]
            if kind == "Service":
                if obj["metadata"]["name"] != "edgion-controller":
                    continue
                del obj["spec"]["clusterIP"]
                obj["spec"]["selector"]["edgion.io/leader"] = "true"
            self.create(obj, kind if kind in ("ClusterRole", "ClusterRoleBinding") else None)
        self.create(yaml.safe_load(self.template("proxy-gateway-class.template.yaml")), "gatewayclass")
        for role in ("controller", "gateway"):
            config = yaml.safe_load(self.template(f"proxy-{role}-config.yaml"))
            if role == "controller":
                config["conf_center"]["ha_mode"] = self.mode
            self.create({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": f"edgion-proxy-{role}-config"},
                         "data": {f"{role}.yaml": yaml.safe_dump(config)}})
        self.kubectl("wait", "--for=condition=complete", "job/edgion-proxy-cert-bootstrap", "--timeout=120s")
        self.create({"apiVersion": API, "kind": "Gateway", "metadata": {"name": "gw"},
                     "spec": {"gatewayClassName": self.name, "listeners": [
                         {"name": "http", "port": ROUTE_PORT, "protocol": "HTTP"}]}})
        self.create({"apiVersion": API, "kind": "HTTPRoute", "metadata": {"name": "route"},
                     "spec": {"parentRefs": [{"name": "gw"}], "rules": [{"filters": [{
                         "type": "RequestRedirect", "requestRedirect": {"hostname": "before.example.org",
                                                                       "statusCode": 302}}]}]}})

    def pod(self, role, name):
        deployment = next(obj for obj in yaml.safe_load_all(self.template("proxy-workloads.template.yaml"))
                          if obj["metadata"]["name"] == f"edgion-proxy-{role}")
        pod = deployment["spec"]["template"]
        pod.update(apiVersion="v1", kind="Pod")
        pod["metadata"]["name"] = name
        pod["metadata"]["labels"]["edgion.io/test-replica"] = name
        pod["spec"]["restartPolicy"] = "Never"
        # The bound volume is ReadWriteOnce; keep all three readers on the bootstrap node.
        job_pod = json.loads(self.kubectl("get", "pod", "-l", "job-name=edgion-proxy-cert-bootstrap",
                                         "-o", "json"))["items"][0]
        pod["spec"]["nodeName"] = job_pod["spec"]["nodeName"]
        container = pod["spec"]["containers"][0]
        if role == "gateway":
            # A synchronized cache can become ready before Pingora binds the listener.
            # kubectl port-forward exits if its first connection reaches a closed port.
            container["readinessProbe"] = {"tcpSocket": {"port": ROUTE_PORT}, "periodSeconds": 1}
        key = "EDGION_ADMIN_TOKEN" if role == "controller" else "EDGION_GATEWAY_ADMIN_TOKEN"
        container.setdefault("env", []).append({"name": key, "valueFrom": {
            "secretKeyRef": {"name": "handoff-admin", "key": "token"}}})
        self.create(pod)
        self.kubectl("wait", "--for=jsonpath={.status.phase}=Running", "pod/" + name, "--timeout=120s")

    def forward(self, pod, remote_ports):
        local = [port() for _ in remote_ports]
        log = self.stack.enter_context(tempfile.TemporaryFile(mode="w+"))
        proc = subprocess.Popen([*self.command, "port-forward", "pod/" + pod,
                                 *(f"{a}:{b}" for a, b in zip(local, remote_ports))],
                                stdout=log, stderr=subprocess.STDOUT)
        for local_port in local:
            self.forwards[local_port] = (proc, log, pod)
        def cleanup():
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        self.stack.callback(cleanup)
        return local

    def request(self, local, path):
        proc, log, pod = self.forwards[local]
        if proc.poll() is not None:
            log.seek(0)
            raise RuntimeError(f"port-forward to {pod} exited ({proc.returncode}): {log.read()}")
        conn = http.client.HTTPConnection("127.0.0.1", local, timeout=2)
        try:
            headers = {"Host": "handoff.example.org"}
            if path == "/api/v1/server-info":
                headers["Authorization"] = f"Bearer {self.token}"
            conn.request("GET", path, headers=headers)
            res = conn.getresponse()
            return res.status, res.getheader("Location"), res.read()
        finally:
            conn.close()

    def server_id(self, local):
        code, _, body = self.request(local, "/api/v1/server-info")
        if code != 200:
            return None
        info = json.loads(body)["data"]
        return info["server_id"] if info["ready"] else None

    def route(self, local, hostname):
        code, location, _ = self.request(local, "/handoff")
        return code == 302 and location and urlsplit(location).hostname == hostname

    def endpoints(self):
        slices = json.loads(self.kubectl("get", "endpointslices", "-l",
                                         "kubernetes.io/service-name=edgion-controller", "-o", "json"))["items"]
        return {ep["targetRef"]["name"] for item in slices for ep in (item["endpoints"] or [])
                if ep.get("conditions", {}).get("ready") is True}

    def identity(self, name):
        obj = self.get("pod", name)
        return (obj["metadata"]["uid"], obj["status"]["containerStatuses"][0]["containerID"],
                obj["status"]["containerStatuses"][0]["restartCount"])

    def change_holder(self, previous, holder):
        for _ in range(6):
            lease = self.get("lease", LEASE)
            assert lease["spec"]["holderIdentity"] == previous, "Unexpected concurrent Lease holder"
            lease["spec"].update(holderIdentity=holder, leaseDurationSeconds=120,
                                 renewTime=datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ"))
            try:
                self.kubectl("replace", "-f", "-", obj=lease)
                return
            except RuntimeError as error:
                if "Conflict" not in str(error):
                    raise
        raise AssertionError("Lease transfer conflicts exhausted")

    def sessions(self, pod):
        logs = self.kubectl("logs", pod)
        starts = logs.count("WatchServerMeta stream started")
        members = logs.count("Gateway client registered") - logs.count("Gateway client unregistered")
        return starts, members

    def change_redirect_and_verify(self, hostname, server_id, gateways):
        self.kubectl("patch", "httproute", "route", "--type=json", "-p", json.dumps([{
            "op": "replace", "path": "/spec/rules/0/filters/0/requestRedirect/hostname", "value": hostname}]))
        for pod, (admin, traffic) in gateways.items():
            wait_for(lambda: self.server_id(admin) == server_id and self.route(traffic, hostname),
                     f"{pod} serves the changed redirect to {hostname}", 60)

    def start_controllers(self):
        self.provision()
        self.create({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": "handoff-admin"},
                     "stringData": {"token": self.token}})
        self.pod("controller", "a")
        self.kubectl("wait", "--for=condition=Ready", "pod/a", "--timeout=120s")
        a, probe = self.forward("a", [12152, 12153])
        first = wait_for(lambda: self.server_id(a), "A publishes its epoch", 120)
        self.pod("controller", "b")
        return a, probe, first

    def execute(self):
        a, probe, first = self.start_controllers()
        self.pod("gateway", "gateway")
        self.kubectl("wait", "--for=condition=Ready", "pod/gateway", "--timeout=120s")
        gw, traffic = self.forward("gateway", [12160, ROUTE_PORT])
        wait_for(lambda: self.server_id(gw) == first and self.route(traffic, "before.example.org"),
                 "original Gateway serves the original route from A", 120)
        original = {name: self.identity(name) for name in ("a", "b", "gateway")}
        def registered_on_a():
            starts, members = self.sessions("a")
            return starts if members == 1 else 0
        starts = wait_for(registered_on_a, "A registered the original Gateway")
        assert self.sessions("b") == (0, 0)
        old_term = self.get("lease", LEASE)["metadata"]["annotations"]["edgion.io/leader-term"]
        self.change_holder("a", "test-gap")
        wait_for(lambda: self.endpoints() == set(), "leader Service has no eligible backend", 45)
        if self.mode == "leader-only":
            wait_for(lambda: self.request(probe, "/ready")[0] == 503, "A withdrew its serving epoch")
            wait_for(lambda: self.sessions("a")[1] == 0, "A retired the original registration")
        for _ in range(3):
            assert self.route(traffic, "before.example.org"), "Gateway lost the original route during handoff"
            time.sleep(0.25)
        self.change_holder("test-gap", "b")
        wait_for(lambda: self.endpoints() == {"b"}, "B elected and exposed by the same Service", 90)
        b, = self.forward("b", [12152])
        lease = self.get("lease", LEASE)
        assert lease["spec"]["holderIdentity"] == "b"
        assert lease["metadata"]["annotations"]["edgion.io/leader-term"] != old_term
        second = wait_for(lambda: self.server_id(b), "B serves a valid server ID", 60)
        assert second != first
        expected = second if self.mode == "leader-only" else first
        if self.mode == "leader-only":
            wait_for(lambda: self.sessions("b")[1] == 1, "metadata session reached B")
        wait_for(lambda: self.server_id(gw) == expected and self.route(traffic, "before.example.org"),
                 "original Gateway serves the old redirect after leadership transfer", 60)
        self.change_redirect_and_verify("after.example.org", expected, {"gateway": (gw, traffic)})
        if self.mode == "all-serve":
            assert self.server_id(a) == first and self.sessions("a") == (starts, 1)
            assert self.sessions("b") == (0, 0), "all-serve follower unnecessarily reconnected"
        assert original == {name: self.identity(name) for name in original}, "A process restarted during handoff"
        print(f"PASS {self.mode}: A={first} B={second} Gateway={expected}, old and new routes verified", flush=True)

    def cold_start(self):
        _, probe, first = self.start_controllers()
        original = {name: self.identity(name) for name in ("a", "b")}
        term_a = self.get("lease", LEASE)["metadata"]["annotations"]["edgion.io/leader-term"]
        service = self.get("service", "edgion-controller")["spec"]
        selector = service["selector"]

        # Hold the routing window open until the cold Gateway has connected to A.
        # Only this test-owned Service is affected. TCP and mTLS stay end to end.
        def select_endpoints(labels, publish_unready):
            self.kubectl("patch", "service", "edgion-controller", "--type=json", "-p", json.dumps([
                {"op": "replace", "path": "/spec/selector", "value": labels},
                {"op": "add", "path": "/spec/publishNotReadyAddresses", "value": publish_unready},
            ]))

        select_endpoints({"edgion.io/test-replica": "a"}, True)
        self.change_holder("a", "test-gap")
        wait_for(lambda: self.request(probe, "/ready")[0] == 503 and self.endpoints() == {"a"},
                 "A withdrew its provider while the Service still points to A")
        self.pod("gateway", "gateway")
        original["gateway"] = self.identity("gateway")
        gateway_ip = self.get("pod", "gateway")["status"]["podIP"]

        def gateway_connected_to_a():
            sockets = self.kubectl("exec", "a", "--", "ss", "-Hnt", "state", "established", "sport = :12151")
            return any(line.split()[-1].rsplit(":", 1)[0].strip("[]").removeprefix("::ffff:") == gateway_ip
                       for line in sockets.splitlines())

        wait_for(gateway_connected_to_a, "cold Gateway opened its gRPC transport to withdrawn A")
        assert self.sessions("a") == (0, 0), "Gateway already established a metadata session on A"
        self.change_holder("test-gap", "b")
        select_endpoints(selector, service.get("publishNotReadyAddresses", False))
        wait_for(lambda: self.endpoints() == {"b"}, "only B is eligible behind the original Service", 90)
        lease = self.get("lease", LEASE)
        assert lease["spec"]["holderIdentity"] == "b"
        assert lease["metadata"]["annotations"]["edgion.io/leader-term"] != term_a
        b, = self.forward("b", [12152])
        second = wait_for(lambda: self.server_id(b), "B serves configuration")
        assert first != second

        # A fresh client is a control for Service, certificate and route readiness.
        self.pod("gateway", "control")

        def verify_sync(pod, hostname):
            def ready():
                obj = self.get("pod", pod)
                status = obj["status"]["containerStatuses"][0]
                if "terminated" in status["state"]:
                    failure = next((line for line in self.kubectl("logs", pod).splitlines()
                                    if "Failed to obtain controller server info" in line), "")
                    raise AssertionError(f"{pod} exited during bootstrap (B={second}): {failure}")
                return status["ready"]

            wait_for(ready, f"{pod} completes cold startup with B", 120)
            admin, traffic = self.forward(pod, [12160, ROUTE_PORT])
            wait_for(lambda: self.server_id(admin) == second and self.route(traffic, hostname),
                     f"{pod} serves B's HTTPRoute redirect to {hostname}")
            return admin, traffic

        gateways = {"control": verify_sync("control", "before.example.org")}
        self.change_redirect_and_verify("after.example.org", second, gateways)
        print(f"Cold handoff: first connection reached A={first}; control applied a route update from B={second}",
              flush=True)
        gateways["gateway"] = verify_sync("gateway", "after.example.org")
        self.change_redirect_and_verify("updated-again.example.org", second, gateways)
        assert original == {name: self.identity(name) for name in original}, "A test process was replaced"
        print(f"PASS cold-start: original Gateway synchronized with B={second} and applied a later update", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--context", required=True)
    parser.add_argument("--image", required=True, help="Isolated test image built from the checkout under test")
    parser.add_argument("--pull-policy", choices=["IfNotPresent", "Always", "Never"], default="IfNotPresent")
    parser.add_argument("--scenario", choices=["serving", "cold-start"], default="serving",
                        help="Run both already-serving HA modes, or inject handoff during single-address bootstrap")
    args = parser.parse_args()
    for mode in (("leader-only",) if args.scenario == "cold-start" else ("leader-only", "all-serve")):
        with ExitStack() as stack:
            scenario = Scenario(args, mode, stack)
            print(f"Starting {args.scenario} {mode} in {scenario.name}", flush=True)
            if args.scenario == "cold-start":
                scenario.cold_start()
            else:
                scenario.execute()


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt()))
    main()
