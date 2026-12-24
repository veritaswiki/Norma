#!/usr/bin/env python3
"""Unit and negative tests for scripts/check-mcp-registry.py."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "check-mcp-registry.py"


def load_module():
    spec = importlib.util.spec_from_file_location("check_mcp_registry", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


MOD = load_module()


class McpRegistryTests(unittest.TestCase):
    def _copy_fixture(self) -> Path:
        tmp = Path(tempfile.mkdtemp(prefix="norma-mcp-registry-test-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        for rel in (
            "Cargo.toml",
            "packaging/mcp-registry/server.json",
            "packaging/mcp-registry/README.md",
        ):
            src = REPO_ROOT / rel
            dst = tmp / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
        return tmp

    def _mutate_manifest(self, tmp: Path, mutator) -> dict[str, object]:
        path = tmp / "packaging/mcp-registry/server.json"
        doc = json.loads(path.read_text(encoding="utf-8"))
        mutator(doc)
        path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")
        return MOD.check_repo(tmp)

    def test_current_repo_passes(self) -> None:
        result = MOD.check_repo(REPO_ROOT)
        self.assertTrue(result["ok"], f"expected clean pass, got errors: {result['errors']}")
        self.assertEqual(result["version"], "0.4.3")

    def test_top_level_version_drift_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(tmp, lambda d: d.__setitem__("version", "0.4.1"))
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("version-parity" in err for err in result["errors"]),
            f"expected version-parity error, got: {result['errors']}",
        )

    def test_package_version_drift_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp, lambda d: d["packages"][0].__setitem__("version", "0.4.1")
        )
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("packages-stdio" in err and "version mismatch" in err for err in result["errors"]),
            f"expected package version mismatch error, got: {result['errors']}",
        )

    def test_missing_required_field_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(tmp, lambda d: d.pop("description"))
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("required-fields" in err for err in result["errors"]),
            f"expected required-fields error, got: {result['errors']}",
        )

    def test_non_stdio_transport_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp, lambda d: d["packages"][0]["transport"].__setitem__("type", "streamable-http")
        )
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("packages-stdio" in err and "stdio" in err for err in result["errors"]),
            f"expected stdio transport error, got: {result['errors']}",
        )

    def test_invalid_file_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp, lambda d: d["packages"][0].__setitem__("fileSha256", "not-a-sha256")
        )
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("fileSha256" in err for err in result["errors"]),
            f"expected fileSha256 error, got: {result['errors']}",
        )

    def test_description_over_100_chars_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(tmp, lambda d: d.__setitem__("description", "x" * 101))
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("description" in err for err in result["errors"]),
            f"expected description length error, got: {result['errors']}",
        )

    def test_placeholder_and_secret_detection_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp,
            lambda d: d["packages"][0]["environmentVariables"][0].__setitem__(
                "description", "TODO replace /home/alice/secret"
            ),
        )
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("hygiene-privacy" in err for err in result["errors"]),
            f"expected hygiene-privacy error, got: {result['errors']}",
        )


if __name__ == "__main__":
    unittest.main()
