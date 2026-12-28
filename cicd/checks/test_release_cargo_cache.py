#!/usr/bin/env python3
"""Check the release cache keys without dispatching the publishing workflow."""

from pathlib import Path
import re
import unittest

import yaml


GITHUB = Path(__file__).resolve().parents[2] / ".github"
WORKFLOW = yaml.safe_load((GITHUB / "workflows/build-image.yml").read_text(encoding="utf-8"))
ACTION = yaml.safe_load((GITHUB / "actions/setup-rust/action.yml").read_text(encoding="utf-8"))
PREPARE = WORKFLOW["jobs"]["prepare-cargo-cache"]
BUILD = WORKFLOW["jobs"]["build-binaries"]
MATRIX = BUILD["strategy"]["matrix"]["include"]


def expand(template, values):
    return re.sub(r"\$\{\{\s*(.*?)\s*\}\}", lambda match: values[match[1]], template)


class ReleaseCargoCacheTests(unittest.TestCase):
    def cache_step(self, steps):
        caches = [step for step in steps if step.get("uses", "").startswith("actions/cache@")]
        self.assertEqual(len(caches), 1, "Expected a single cache step in this job or action")
        return caches[0]["with"]

    def registry(self, job, lock, matrix=None):
        (setup,) = [step for step in job["steps"] if step.get("uses") == "./.github/actions/setup-rust"]
        values = {
            "runner.os": "Linux",
            "env.RUST_VERSION": WORKFLOW["env"]["RUST_VERSION"],
            "hashFiles('**/Cargo.lock')": lock,
            **{f"matrix.{key}": value for key, value in (matrix or {}).items()},
        }
        inputs = {key: expand(value, values) for key, value in setup["with"].items()}
        self.assertEqual(inputs["cache-enabled"], "true")
        values.update({f"inputs.{key}": value for key, value in inputs.items()})
        cache = self.cache_step(ACTION["runs"]["steps"])
        return {key: expand(value, values).splitlines() for key, value in cache.items()}

    def test_registry_warmup_and_lock_change(self):
        self.assertEqual(BUILD["needs"], "prepare-cargo-cache")
        self.assertEqual(BUILD["runs-on"], PREPARE["runs-on"])
        current = self.registry(PREPARE, "current")
        previous = self.registry(PREPARE, "previous")
        self.assertEqual(current["path"], ["~/.cargo/registry", "~/.cargo/git"])
        prefix = f"Linux-cargo-registry-{WORKFLOW['env']['RUST_VERSION']}-"
        self.assertEqual(current["key"], [prefix + "current"])
        self.assertEqual(current["restore-keys"], [prefix, "Linux-cargo-registry-"])
        self.assertTrue(previous["key"][0].startswith(prefix))
        self.assertNotEqual(current["key"], previous["key"])
        for entry in MATRIX:
            with self.subTest(arch=entry["arch"]):
                self.assertEqual(self.registry(BUILD, "current", entry), current)

    def test_only_target_is_cached_separately_per_triple(self):
        cache = self.cache_step(BUILD["steps"])
        self.assertEqual(cache["path"], "target")
        self.assertEqual({entry["arch"] for entry in MATRIX}, {"amd64", "arm64"})
        self.assertEqual(len({entry["target"] for entry in MATRIX}), len(MATRIX))
        for entry in MATRIX:
            target = entry["target"]
            values = {"matrix.target": target, "hashFiles('**/Cargo.lock')": "current"}
            self.assertEqual(expand(cache["key"], values), f"target-{target}-current")
            self.assertEqual(expand(cache["restore-keys"], values).splitlines(), [f"target-{target}-"])


if __name__ == "__main__":
    unittest.main()
