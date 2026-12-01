#!/usr/bin/env python3
"""HTTPRoute/Basic probe for test_client -g --dynamic-scenario ServiceSliceSourceIndex."""

import argparse
import json
import os
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from http.client import HTTPConnection, HTTPSConnection
from urllib.parse import urlsplit


NAMESPACE = "edgion-test"
CONTROL_HOST = "nil-ready.example.com"


def request(connection, path, *, method="GET", headers=None, body=None):
    """Make one bounded request on a fresh connection, without redirect or retry."""
    try:
        connection.request(method, path, body=body, headers=headers or {})
        response = connection.getresponse()
        data = response.read(1024 * 1024 + 1)
        if len(data) > 1024 * 1024:
            raise AssertionError("Response exceeded the fixture byte cap")
        return response.status, response.getheader("Location"), data
    finally:
        connection.close()


class Admin:
    def __init__(self, url, token):
        self.url = urlsplit(url)
        self.connection = {"http": HTTPConnection, "https": HTTPSConnection}[self.url.scheme]
        self.headers = {"Authorization": "Bearer " + token, "Content-Type": "application/yaml"}

    def request(self, path, **kwargs):
        connection = self.connection(self.url.hostname, self.url.port, timeout=2)
        return request(connection, self.url.path.rstrip("/") + path, headers=self.headers, **kwargs)


class Scenario:
    def __init__(self, args):
        self.controller = Admin(args.controller_url, os.getenv(
            "EDGION_ADMIN_TOKEN", "integration-controller-admin-token-0123456789"))
        self.gateway = Admin(args.gateway_url, os.getenv(
            "EDGION_GATEWAY_ADMIN_TOKEN", "integration-gateway-admin-token-0123456789"))
        self.target = (args.target_host, args.http_port)
        self.name = "slice-index-" + uuid.uuid4().hex[:12]
        self.host = self.name + ".example.com"

    def delete(self, kind, name):
        path = f"/api/v1/namespaced/{kind}/{NAMESPACE}/{name}"
        status, _, _ = self.controller.request(path, method="DELETE")
        if status not in (200, 204, 404):
            raise AssertionError(f"DELETE {path} returned HTTP {status}")

    def create(self, cleanup, kind, name, version, *, labels=None, **fields):
        metadata = {"name": name, "namespace": NAMESPACE}
        if labels:
            metadata["labels"] = labels
        resource = {"apiVersion": version, "kind": kind, "metadata": metadata, **fields}
        path = f"/api/v1/namespaced/{kind}/{NAMESPACE}"
        # Names are invocation-owned. POST can persist the object before its response fails.
        cleanup.callback(self.delete, kind, name)
        status, _, _ = self.controller.request(path, method="POST", body=json.dumps(resource))
        if status not in (200, 201):
            raise AssertionError(f"POST {path} ({name}) returned HTTP {status}")

    def add_slice(self, cleanup, suffix, port):
        self.create(cleanup, "EndpointSlice", f"{self.name}-{suffix}", "discovery.k8s.io/v1",
                    labels={"kubernetes.io/service-name": self.name},
                    addressType="IPv4", ports=[{"name": "http", "port": port, "protocol": "TCP"}],
                    endpoints=[{"addresses": ["127.0.0.1"], "conditions": {"ready": True}}])

    def traffic(self, host, path):
        return request(HTTPConnection(*self.target, timeout=2), path, headers={"Host": host, "Connection": "close"})

    def backend(self, host):
        status, _, body = self.traffic(host, "/echo")
        if status == 503:
            return None
        line = body.split(b"\n", 1)[0]
        if status != 200 or not line.startswith(b"Server: 0.0.0.0:"):
            raise AssertionError(f"{host} returned HTTP {status} without a test_server endpoint")
        return int(line.rsplit(b":", 1)[1])

    def check_control(self, label):
        actual = self.backend(CONTROL_HOST)
        if actual != 30001:
            raise AssertionError(f"{label}: unrelated Service returned {actual}, expected 30001")

    def wait_route(self):
        # The route and Service are synchronized independently. A unique redirect proves
        # this route has been installed before we start changing Service membership.
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            status, location, _ = self.traffic(self.host, "/route-ready")
            if status == 302 and location and urlsplit(location).hostname == self.host:
                self.check_control("route setup")
                return
            time.sleep(0.1)
        raise AssertionError(f"{self.host} did not install its readiness redirect")

    def wait_membership(self, label, ports):
        expected = sorted(f"127.0.0.1:{port}" for port in ports)
        path = f"/api/v1/testing/services/{NAMESPACE}/{self.name}/ports/80/ready-endpoints"
        deadline = time.monotonic() + 20
        actual = None
        while time.monotonic() < deadline:
            self.check_control(label)
            status, _, body = self.gateway.request(path)
            if status == 200:
                actual = json.loads(body)
                if actual == expected:
                    break
            elif status == 409:
                actual = "pending"
            else:
                raise AssertionError(f"{label}: membership read returned HTTP {status}")
            time.sleep(0.1)
        else:
            raise AssertionError(f"{label}: expected active {expected}, last observation {actual}")

    def wait_phase(self, label, *ports):
        self.wait_membership(label, ports)
        self.check_phase(label, ports)

    def change_with_live_traffic(self, label, update, before, after):
        def apply_and_wait():
            update()
            self.wait_membership(label, after)

        allowed = set(before) | set(after)
        with ThreadPoolExecutor(max_workers=1) as pool:
            publication = pool.submit(apply_and_wait)
            while True:
                port = self.backend(self.host)
                if port not in allowed:
                    raise AssertionError(f"{label}: unexpected upstream {port} during update, expected {allowed}")
                if publication.done():
                    break
            publication.result()
        self.check_phase(label, after)

    def check_phase(self, label, ports):
        # After activation, a single stale response is a failure even if the next
        # round-robin turn would select a valid socket.
        allowed = set(ports) or {None}
        seen = set()
        for _ in range(4):
            port = self.backend(self.host)
            if port not in allowed:
                raise AssertionError(f"{label}: unexpected upstream {port} after publication of {ports}")
            seen.add(port)
        if seen != allowed:
            raise AssertionError(f"{label}: only observed {seen} after publication of {ports}")
        self.check_control(label)
        print(f"PASS {label}: active ports={ports}, upstream={seen}, control=30001", flush=True)

    def run(self):
        with ExitStack() as cleanup:
            self.create(cleanup, "Service", self.name, "v1",
                        spec={"ports": [{"name": "http", "port": 80, "targetPort": "http"}]})
            self.create(cleanup, "HTTPRoute", self.name, "gateway.networking.k8s.io/v1",
                        spec={"parentRefs": [{"name": "http-test-gateway"}], "hostnames": [self.host],
                              "rules": [{"matches": [{"path": {"type": "Exact", "value": "/route-ready"}}],
                                         "filters": [{"type": "RequestRedirect", "requestRedirect": {
                                             "hostname": self.host, "scheme": "https", "statusCode": 302}}]},
                                        {"backendRefs": [{"name": self.name, "port": 80}]}]})
            self.wait_route()
            self.add_slice(cleanup, "base", 30002)
            self.wait_phase("base", 30002)
            self.change_with_live_traffic("add sibling", lambda: self.add_slice(cleanup, "extra", 30003),
                                         (30002,), (30002, 30003))
            self.change_with_live_traffic("withdraw sibling", lambda: self.delete("EndpointSlice", self.name + "-extra"),
                                         (30002, 30003), (30002,))
            self.add_slice(cleanup, "extra", 30001)
            self.wait_phase("recreate same key with new port", 30002, 30001)
            self.delete("EndpointSlice", self.name + "-base")
            self.wait_phase("withdraw original", 30001)
            self.delete("EndpointSlice", self.name + "-extra")
            self.wait_phase("withdraw last")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--controller-url", required=True)
    parser.add_argument("--gateway-url", required=True)
    parser.add_argument("--target-host", required=True)
    parser.add_argument("--http-port", required=True, type=int)
    Scenario(parser.parse_args()).run()
