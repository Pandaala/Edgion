#!/usr/bin/env python3
"""Check cache retention after runtime Gateway publication using an isolated counting origin."""

import argparse
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import tempfile
from threading import Thread

from test_debug_access_log_wire import HOST, ROOT, Topology, http, require, resource, values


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
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class CacheTopology(Topology):
    origin = None

    def start(self, name, args, ports):
        if name != "test_server":
            return super().start(name, args, ports)
        self.reservations.pop("backend").close()
        self.origin = ThreadingHTTPServer(("127.0.0.1", self.ports["backend"]), Origin)
        self.origin.catalog_requests = 0
        Thread(target=self.origin.serve_forever, daemon=True).start()

    def close(self):
        super().close()
        if self.origin:
            self.origin.shutdown()
            self.origin.server_close()


def check(topology):
    topology.prepare()
    topology.publish(resource("EdgionPlugins", "boundary", {"requestPlugins": [
        {"type": "ResponseCache", "config": {"sharePublicGet": True, "maxTtl": "100s"}}
    ]}), update=True)

    def request(path):
        code, headers, body = http(topology.ports["gateway"], path, headers={"Host": HOST})
        require(code == 200, f"GET {path} returned {code}")
        return bool(values(headers, "Age")), body

    baseline = topology.wait("warm catalog", lambda: (reply := request("/catalog"))[0] and reply)
    before = topology.origin.catalog_requests
    gateway = json.loads((topology.work / "conf/Gateway_debug-wire_wire.yaml").read_text())
    annotations = gateway["metadata"].setdefault("annotations", {})

    def publish_and_observe(marker):
        annotations["edgion.io/metrics-test-key"] = marker
        topology.publish(gateway, update=True)

        def applied():
            # Only a request through the newly published listener can emit this label.
            request("/probe")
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
            check(topology)
        finally:
            topology.close()
    print("Gateway metadata retained the cached response; SNI policy change produced one origin fill.")
