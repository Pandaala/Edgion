"""Exercise standalone package staging without an ELF toolchain or Docker."""
from collections import Counter
import importlib.util
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "deploy/standalone/packaging/scripts/build_packages.py"
spec = importlib.util.spec_from_file_location("build_packages", SCRIPT)
packages = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packages)
PRODUCTS = ("edgion-controller", "edgion-gateway", "edgion-cli")


def resolved_manifest(root, filename, numbering=None):
    """Compare complete specs with stage-local references replaced by their bytes."""
    manifest = json.loads((root / filename).read_text())

    def read(src):
        return (root / Path(src).relative_to("/stage")).read_bytes()

    for item in manifest["contents"]:
        if numbering is not None:
            numbering.append(item["src"])
        item["src"] = read(item["src"])
    for scripts in (manifest["scripts"], manifest.get("rpm", {}).get("scripts", {})):
        for phase, src in scripts.items():
            scripts[phase] = read(src)
    return manifest


class PackageStagingTests(unittest.TestCase):
    def test_independent_entries_and_isolated_copies(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first, second = root / "a/README", root / "b/README"
            for path in (first, second):
                path.parent.mkdir()
                path.write_text(path.parent.name)
            stage = packages.PackageStage(root, stage_only=False)
            with patch.object(Path, "iterdir", side_effect=AssertionError("asset directory scan")):
                doc = stage.content(first, "/doc")
                config = stage.content(first, "/config", 0o640, "config|noreplace", "service")
                other = stage.content(second, "/other")
            first.write_text("changed")
            second.unlink()
            self.assertEqual(doc["src"], config["src"])
            self.assertEqual(config["dst"], "/config")
            self.assertEqual(config["type"], "config|noreplace")
            self.assertEqual(doc["dst"], "/doc")
            self.assertNotIn("type", doc)
            self.assertEqual(doc["file_info"], {"mode": 0o644, "owner": "root", "group": "root"})
            self.assertEqual(config["file_info"], {"mode": 0o640, "owner": "root", "group": "service"})
            for entry, expected in ((doc, "a"), (other, "b")):
                self.assertEqual((root / Path(entry["src"]).relative_to("/stage")).read_text(), expected)

    def test_normal_builds_match_self_contained_retained_manifests(self):
        for fmt in ("deb", "rpm", "all"):
            with self.subTest(fmt=fmt), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                binaries = root / "bin"
                binaries.mkdir()
                for name in PRODUCTS:
                    (binaries / name).write_text(name)
                output = root / "out"
                argv = [str(SCRIPT), "--version", "1.0.0", "--binaries", str(binaries),
                        "--output", str(output), "--format", fmt]
                actual = {}

                def package(command, check):
                    mount = command[command.index("--mount") + 1]
                    stage = Path(mount.removeprefix("type=bind,source=").removesuffix(",target=/stage,readonly"))
                    filename = Path(command[command.index("--config") + 1]).name
                    actual[filename] = resolved_manifest(stage, filename)

                with patch.object(packages, "elf_metadata", return_value={"needed": ["libc.so.6"]}), \
                        patch.object(packages.subprocess, "run", side_effect=package) as docker:
                    with patch.object(sys, "argv", argv), patch.object(shutil, "copyfile", wraps=shutil.copyfile) as copy:
                        packages.main()
                    copies = Counter(call.args[0] for call in copy.call_args_list)
                    self.assertEqual(set(copies.values()), {1})
                    for name in PRODUCTS:
                        self.assertEqual(copies[binaries / name], 1)
                    docker.reset_mock()
                    with patch.object(sys, "argv", argv + ["--stage-only"]):
                        packages.main()
                    docker.assert_not_called()

                shutil.rmtree(binaries)
                retained = output / "stage-1.0.0-1"
                numbering = []
                formats = ("deb", "rpm") if fmt == "all" else (fmt,)
                self.assertEqual(len(actual), len(formats) * len(PRODUCTS))
                for kind in formats:
                    for name in PRODUCTS:
                        filename = f"{name}-{kind}.json"
                        expected = resolved_manifest(retained, filename, numbering)
                        self.assertEqual(actual[filename], expected)
                        for item in expected["contents"]:
                            if item["dst"].startswith("/etc/"):
                                group = "root" if kind == "deb" else name
                                self.assertEqual(item["type"], "config|noreplace")
                                self.assertEqual(item["file_info"], {"mode": 0o640, "owner": "root", "group": group})
                self.assertEqual(numbering, [f"/stage/assets/{i}" for i in range(len(numbering))])


if __name__ == "__main__":
    unittest.main()
