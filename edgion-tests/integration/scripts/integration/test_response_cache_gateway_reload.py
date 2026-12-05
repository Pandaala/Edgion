#!/usr/bin/env python3
"""Check cache retention across Gateway and HTTPRoute publication with counting origins."""

import argparse
from http.client import HTTPConnection
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import tempfile
from threading import Event, Thread
import uuid

from test_debug_access_log_wire import HOST, ROOT, Topology, http, require, resource, values, write_json


class Origin(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = b"ready"
        self.send_response(200)
        if self.path == "/catalog":
            self.server.catalog_requests += 1
            body = f"catalog-{self.server.catalog_requests}".encode()
            self.send_header("Cache-Control", "public, max-age=120")
        elif self.path.startswith("/products/"):
            body = self.server.version
            if self.path != "/products/probe":
                self.send_header("Cache-Control", "public, max-age=120")
            if self.path == "/products/late" and self.server.version == b"v1":
                self.server.late_started.set()
                if not self.server.release_late.wait(50):
                    return
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class CacheTopology(Topology):
    origin = None
    replacement = None

    def route(self, debug):
        route = super().route(debug)
        route["spec"]["rules"][0]["matches"][0]["path"]["value"] = "/catalog"
        return route

    def cached_get(self, path):
        code, headers, body = http(self.ports["gateway"], path, headers={"Host": HOST})
        require(code == 200, f"GET {path} returned {code}")
        return bool(values(headers, "Age")), body

    def start(self, name, args, ports):
        if name != "test_server":
            return super().start(name, args, ports)
        self.reservations.pop("backend").close()
        self.origin = ThreadingHTTPServer(("127.0.0.1", self.ports["backend"]), Origin)
        self.origin.catalog_requests = 0
        self.origin.version = b"v1"
        self.origin.late_started = Event()
        self.origin.release_late = Event()
        Thread(target=self.origin.serve_forever, daemon=True).start()
        self.replacement = ThreadingHTTPServer(("127.0.0.1", 0), Origin)
        self.replacement.catalog_requests = 0
        self.replacement.version = b"v2"
        Thread(target=self.replacement.serve_forever, daemon=True).start()
        # Seed both backends before the Controller starts so the route update
        # changes only the HTTPRoute, with no competing discovery changes.
        conf = self.work / "conf"
        for kind in ("Service", "EndpointSlice"):
            obj = json.loads((conf / f"{kind}_debug-wire_backend.yaml").read_text())
            obj["metadata"]["name"] = "replacement"
            if kind == "Service":
                obj["spec"]["ports"][0].update(port=self.replacement.server_port,
                                              targetPort=self.replacement.server_port)
            else:
                obj["metadata"]["labels"]["kubernetes.io/service-name"] = "replacement"
                obj["ports"][0]["port"] = self.replacement.server_port
            write_json(conf / f"{kind}_debug-wire_replacement.yaml", obj)

    def close(self):
        super().close()
        if self.origin:
            self.origin.release_late.set()
            self.origin.shutdown()
            self.origin.server_close()
        if self.replacement:
            self.replacement.shutdown()
            self.replacement.server_close()


def check_route_reload(topology):
    request = topology.cached_get
    products = topology.route(False)
    products["metadata"]["name"] = "products"
    rule = products["spec"]["rules"][0]
    rule["matches"][0]["path"]["value"] = "/products"
    topology.publish(products)
    topology.wait("products runtime on v1", lambda: http(
        topology.ports["gateway"], "/products/probe", headers={"Host": HOST})[2] == b"v1")
    topology.wait("warm v1 products", lambda: request("/products/item") == (True, b"v1"))
    baseline = topology.wait("warm independent catalog", lambda: (reply := request("/catalog"))[0] and reply)
    before = topology.origin.catalog_requests

    late = HTTPConnection("127.0.0.1", topology.ports["gateway"], timeout=50)
    try:
        trace = uuid.uuid4().hex
        late.request("GET", "/products/late", headers={
            "Host": HOST, "traceparent": f"00-{trace}-0123456789abcdef-00", "access_log": "test_store",
        })
        require(topology.origin.late_started.wait(5), "old request did not reach v1")
        rule["backendRefs"] = [{"name": "replacement", "port": topology.replacement.server_port}]
        topology.publish(products, update=True)
        topology.wait("products runtime on v2", lambda: request("/products/probe")[1] == b"v2")
        require(request("/catalog") == baseline and topology.origin.catalog_requests == before,
                f"changing products evicted catalog: origin requests {before} -> {topology.origin.catalog_requests}")
        require(request("/products/item") == (False, b"v2") and request("/products/item") == (True, b"v2"),
                "updated route did not fill and replay from v2")
        topology.origin.release_late.set()
        old = late.getresponse()
        require(old.status == 200 and old.read() == b"v1", "in-flight request did not finish on v1")
        # Terminal logging follows the cache publication check. Receiving the
        # body alone could race that check and miss a bad late insertion.
        topology.terminal_log(trace)
        require(request("/products/late") == (False, b"v2") and request("/products/late") == (True, b"v2"),
                "late v1 fill was visible to the new route")
        print(f"HTTPRoute backend replacement: catalog origin requests {before} -> {topology.origin.catalog_requests}; "
              "v2 filled and replayed after the late v1 response.", flush=True)
    finally:
        topology.origin.release_late.set()
        late.close()


def check_gateway_reload(topology):
    request = topology.cached_get
    baseline = topology.wait("warm catalog", lambda: (reply := request("/catalog"))[0] and reply)
    before = topology.origin.catalog_requests
    gateway = json.loads((topology.work / "conf/Gateway_debug-wire_wire.yaml").read_text())
    annotations = gateway["metadata"].setdefault("annotations", {})

    def publish_and_observe(marker):
        annotations["edgion.io/metrics-test-key"] = marker
        topology.publish(gateway, update=True)

        def applied():
            # Only a request through the newly published listener can emit this label.
            request("/catalog/probe")
            code, _, metrics = http(topology.ports["gw_metrics"], "/metrics")
            return code == 200 and f'test_key="{marker}"'.encode() in metrics

        topology.wait("new listener runtime", applied)

    annotations["example.org/ticket"] = "42"
    publish_and_observe("cache-metadata")
    require(request("/catalog") == baseline and topology.origin.catalog_requests == before,
            "operational metadata retired a warm response")

    annotations["edgion.io/require-sni-host-match"] = "true"
    publish_and_observe("cache-policy")
    hit, fresh = request("/catalog")
    require(not hit and fresh != baseline[1], "new policy replayed the old response")
    require(request("/catalog") == (True, fresh) and topology.origin.catalog_requests == before + 1,
            "new policy did not produce exactly one fresh fill")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/debug")
    args = parser.parse_args()
    binaries = {name: (args.bin_dir / f"edgion-{name}").resolve() for name in ("controller", "gateway")}
    with tempfile.TemporaryDirectory(prefix="edgion-cache-reload-") as directory:
        topology = CacheTopology("replace", Path(directory) / "topology", binaries, 40)
        try:
            topology.prepare()
            topology.publish(resource("EdgionPlugins", "boundary", {"requestPlugins": [
                {"type": "ResponseCache", "config": {"sharePublicGet": True, "maxTtl": "100s"}}
            ]}), update=True)
            check_route_reload(topology)
            check_gateway_reload(topology)
        finally:
            topology.close()
    print("Gateway metadata retained the cached response; SNI policy change produced one origin fill.")
