#!/usr/bin/env python3
"""Require registration of literal edgion.io/* annotation keys in production Rust.

This lexical check covers ordinary and raw string keys. It cannot infer keys
assembled at runtime. Use the generated constants rather than constructing keys.
"""
import re
import sys
from pathlib import Path

from check_metrics_inventory import RUST_NON_CODE

ROOT = Path(__file__).resolve().parents[2]
REGISTRY = "edgion-resources/src/constants/annotations.rs"
ENTRY = re.compile(r'\b([A-Z][A-Z0-9_]*)\s*=>\s*"(edgion\.io/[\w.-]+)"\s*,\s*(\w+)')
KEY = re.compile(r'(?:r#*)?"(edgion\.io/[\w.-]*)"#*')
RAW_READ = re.compile(r'\.\s*(?:get|contains_key)\s*\(\s*(?:\w+::)*([A-Z][A-Z0-9_]*)\s*\)')

# Exact carrier and key pairs, never an exemption for an entire module.
NON_ANNOTATIONS = {
    "edgion.io/v1": ('"apiVersion":', 'api_version:', 'api_version ==', 'api_version !='),
    "edgion.io/gateway-controller": ('Self::new(',),
    "edgion.io/cert-provider": ('options.get(', 'opts.get('),
    "edgion.io/client-certificate-ref": ('OPTION_CLIENT_CERTIFICATE_REF: &str =',),
    "edgion.io/endpoint-origin": ('ENDPOINT_ORIGIN: &str =',),
    "edgion.io/acme-resource": ('EDGION_IO_ACME_RESOURCE: &str =',),
    "edgion.io/managed-by": ('MANAGED_BY_LABEL: &str =', 'EDGION_IO_MANAGED_BY: &str =',
                             'MANAGED_BY: &str =', 'KEY: &str ='),
    "edgion.io/leader": ('"labels": {',),
    "edgion.io/": ('BLOCKED_ANNOTATION_PREFIXES: &[&str] = &["kubectl.kubernetes.io/",',),
}


def registered_keys(source):
    # Only count entries within the actual macro invocation, excluding examples.
    clean = RUST_NON_CODE.sub(lambda m: ' ' if m[0].startswith('/') else m[0], source)
    invocation = re.search(r'\bdefine_annotations!\s*\{([^}]*)}', clean)
    entries = ENTRY.findall(invocation[1]) if invocation else []
    keys = {key: (name, category) for name, key, category in entries}
    if len(keys) != len(entries):
        raise ValueError("Duplicate Edgion annotation registration")
    return keys


def raw_reads(path, source, operators):
    # The shared TCP/TLS parser receives an annotation map without its owner.
    if path == "edgion-gateway/src/routes/common.rs":
        operators = operators - {"TCP_KEEPALIVE_TIME", "TCP_KEEPALIVE_INTERVAL", "TCP_KEEPALIVE_PROBES"}
    code = RUST_NON_CODE.sub(lambda m: ' ' + '\n' * m[0].count('\n'), source)
    for match in RAW_READ.finditer(code):
        if match[1] in operators:
            line = code.count('\n', 0, match.start()) + 1
            yield f"{path}:{line}: use owner.annotation(key::{match[1]}) for typed reads"


def violations(path, source, registered):
    for token in RUST_NON_CODE.finditer(source):
        match = KEY.fullmatch(token[0])
        if not match:
            continue
        key = match[1]
        start = token.start()
        before = source[source.rfind('\n', 0, start) + 1:start].rstrip()
        if key in registered:
            if path != REGISTRY or not before.endswith("=>"):
                line = source.count('\n', 0, start) + 1
                yield f"{path}:{line}: use the generated key instead of inline {key}"
            continue
        if before.endswith(NON_ANNOTATIONS.get(key, ())):
            continue
        if path == REGISTRY and key == "edgion.io/" and before.endswith("key.strip_prefix("):
            continue
        if (path == "edgion-controller/src/conf_mgr/conf_center/kubernetes/leader_election.rs"
                and key == "edgion.io/leader" and before.endswith("values.get(")):
            continue
        # ACME emits these labels in a JSON object rather than via constants.
        if path == "edgion-controller/src/services/acme/service.rs" and (
            (key == "edgion.io/managed-by" and source.startswith(': "acme"', token.end()))
            or (key == "edgion.io/acme-resource" and source.startswith(': acme.metadata.name', token.end()))
        ):
            continue
        line = source.count('\n', 0, start) + 1
        yield f"{path}:{line}: unregistered annotation literal {key}"


def main():
    registered = registered_keys((ROOT / REGISTRY).read_text())
    if not registered:
        sys.exit(f"Cannot read define_annotations! entries in {REGISTRY}")
    errors = []
    operators = {name for name, category in registered.values() if category == "Operator"}
    for file in sorted(ROOT.glob("edgion-*/src/**/*.rs")):
        path = file.relative_to(ROOT).as_posix()
        if path.startswith("edgion-tests/"):
            continue
        source = file.read_text()
        if "edgion.io/" in source:
            errors.extend(violations(path, source, registered))
        if any(name in source for name in operators):
            errors.extend(raw_reads(path, source, operators))
    if errors:
        print(*errors, sep="\n", file=sys.stderr)
        sys.exit(f"Register new annotations in {REGISTRY} and use the generated constants.")
    print(f"Checked production Rust literals against {len(registered)} registered annotations.")


if __name__ == "__main__":
    main()
