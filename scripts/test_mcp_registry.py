#!/usr/bin/env python3
"""Unit and negative tests for scripts/check-mcp-registry.py (Blood v2)."""

from __future__ import annotations

import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import unittest
import zipfile

from scripts.package_preview import package_preview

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
            "workspace.blood",
            "package.lock",
            "packages/norma_core/package.blood",
            "packages/norma_store/package.blood",
            "packages/norma_mcp/package.blood",
            "packages/norma_cli/package.blood",
            "packages/norma_eval/package.blood",
            "packaging/mcp-registry/server.json",
            "packaging/mcpb/manifest.json",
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
        self.assertEqual(result["workspace_version"], "2.0.0")

    def _bundle_fixture(self) -> tuple[Path, Path, Path]:
        tmp = self._copy_fixture()
        version = MOD.parse_workspace_version(tmp)
        for name in ("LICENSE", "NOTICE", "THIRD_PARTY.md", "scripts/preview.py"):
            (tmp / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(REPO_ROOT / name, tmp / name)
        (tmp / "licenses").mkdir()
        (tmp / "licenses/dep.txt").write_text("Dependency license\n")
        (tmp / "dependencies.txt").write_text(f"norma_cli {version} Apache-2.0\n")

        # Sync fixture manifests to workspace version (2.0.0) with the 4 native v2 MCP tools.
        srv_path = tmp / "packaging/mcp-registry/server.json"
        srv = json.loads(srv_path.read_text(encoding="utf-8"))
        srv["version"] = version
        srv["packages"][0]["version"] = version
        srv["packages"][0]["identifier"] = f"https://github.com/veritaswiki/Norma/releases/download/v{version}/norma-{version}-linux-x64.mcpb"
        srv_path.write_text(json.dumps(srv, indent=2) + "\n", encoding="utf-8")

        m_path = tmp / "packaging/mcpb/manifest.json"
        m = json.loads(m_path.read_text(encoding="utf-8"))
        m["version"] = version
        m["tools"] = [
            {"name": "mem_claim", "description": "Append or supersede a causal claim."},
            {"name": "mem_project", "description": "Project budgeted KV-cached context."},
            {"name": "mem_deref", "description": "Read bounded claim/blob payloads and provenance."},
            {"name": "mem_inspect", "description": "Inspect space counts, conflicts, and health."},
        ]
        m_path.write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8")

        binary = tmp / "norma"
        binary.write_bytes(b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00" + bytes(44))
        bundle = tmp / "target" / f"norma-{version}-linux-x64.mcpb"
        return tmp, binary, bundle

    def _build_bundle(self, tmp: Path, binary: Path) -> None:
        package_preview(
            tmp, "linux-x86_64", binary, dependencies_path=tmp / "dependencies.txt", include_mcpb=True,
        )

    def test_bundle_rejects_modified_license_and_extra_file(self) -> None:
        for change in ("modified license", "extra file"):
            with self.subTest(change=change):
                tmp, binary, bundle = self._bundle_fixture()
                self._build_bundle(tmp, binary)
                if change == "modified license":
                    (tmp / "licenses/dep.txt").write_text("Updated dependency license\n")
                if change == "extra file":
                    with zipfile.ZipFile(bundle, "a") as archive:
                        archive.writestr("server/extra", "unexpected")
                digest = hashlib.sha256(bundle.read_bytes()).hexdigest()
                bundle.with_suffix(".mcpb.sha256").write_text(f"{digest}  {bundle.name}\n")
                self._mutate_manifest(tmp, lambda d: d["packages"][0].__setitem__("fileSha256", digest))
                self.assertTrue(any("mcpb-artifact" in e for e in MOD.check_repo(tmp, bundle)["errors"]))

    def test_native_bundle_contents_v2_tools_and_checksum(self) -> None:
        tmp, binary, bundle = self._bundle_fixture()
        version = MOD.parse_workspace_version(tmp)

        def build() -> bytes:
            self._build_bundle(tmp, binary)
            return bundle.read_bytes()

        first = build()
        self.assertEqual(first, build())
        digest = hashlib.sha256(first).hexdigest()
        self.assertEqual(bundle.with_suffix(".mcpb.sha256").read_text(), f"{digest}  {bundle.name}\n")
        with zipfile.ZipFile(bundle) as archive:
            self.assertEqual(archive.read("server/norma"), binary.read_bytes())
            self.assertEqual((archive.getinfo("server/norma").external_attr >> 16) & 0o777, 0o755)
            self.assertIn("package.lock", archive.namelist())
            self.assertIn("NOTICE", archive.namelist())
            self.assertNotIn("__main__.py", archive.namelist())
            self.assertEqual(json.loads(archive.read("manifest.json"))["version"], version)
        self._mutate_manifest(tmp, lambda d: d["packages"][0].__setitem__("fileSha256", digest))
        self.assertTrue(MOD.check_repo(tmp, bundle, require_workspace_match=True)["ok"])

        # Verify v2 4-tool enforcement rejects legacy tool lists on 2.0.0.
        m_path = tmp / "packaging/mcpb/manifest.json"
        m = json.loads(m_path.read_text(encoding="utf-8"))
        m["tools"].append({"name": "mem_assert", "description": "legacy"})
        m_path.write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8")
        self.assertTrue(any("mcpb-v2-tools" in e for e in MOD.check_repo(tmp)["errors"]))

        deps = tmp / "dependencies.txt"
        deps.write_bytes(b"dep \x1b[33m(*)\x1b[0m")
        with self.assertRaisesRegex(ValueError, "terminal escapes"):
            package_preview(tmp, "linux-x86_64", binary, dependencies_path=deps)
        deps.write_text("clean\n")
        binary.write_bytes(b"wrong architecture")
        with self.assertRaisesRegex(ValueError, "ELF"):
            build()

    def test_zipapp_is_not_a_native_bundle(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp, lambda d: d["packages"][0].__setitem__("identifier", "https://github.com/veritaswiki/Norma/demo.pyz")
        )
        self.assertTrue(any("native bundle URL" in e for e in result["errors"]))

    def test_overridden_launch_or_shared_directory_fails(self) -> None:
        tmp = self._copy_fixture()
        path = tmp / "packaging/mcpb/manifest.json"
        original = path.read_text()
        for key in ("command", "directory"):
            with self.subTest(key=key):
                doc = json.loads(original)
                if key == "command":
                    doc["server"]["mcp_config"]["command"] = "other"
                else:
                    doc["user_config"]["data_dir"]["default"] = "shared"
                path.write_text(json.dumps(doc))
                self.assertTrue(any("mcpb-launch" in e for e in MOD.check_repo(tmp)["errors"]))

    def test_top_level_version_drift_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(tmp, lambda d: d.__setitem__("version", "0.4.1"))
        self.assertFalse(result["ok"])
        self.assertTrue(any("mcpb-version" in err or "version mismatch" in err for err in result["errors"]))

    def test_version_ahead_of_workspace_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(tmp, lambda d: d.__setitem__("version", "9.9.9"))
        self.assertFalse(result["ok"])
        self.assertTrue(any("version-parity" in err for err in result["errors"]))

    def test_missing_required_field_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(tmp, lambda d: d.pop("description"))
        self.assertFalse(result["ok"])
        self.assertTrue(any("required-fields" in err for err in result["errors"]))

    def test_non_stdio_transport_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp, lambda d: d["packages"][0]["transport"].__setitem__("type", "streamable-http")
        )
        self.assertFalse(result["ok"])
        self.assertTrue(any("packages-stdio" in err and "stdio" in err for err in result["errors"]))

    def test_invalid_file_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp, lambda d: d["packages"][0].__setitem__("fileSha256", "not-a-sha256")
        )
        self.assertFalse(result["ok"])
        self.assertTrue(any("fileSha256" in err for err in result["errors"]))

    def test_description_over_100_chars_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(tmp, lambda d: d.__setitem__("description", "x" * 101))
        self.assertFalse(result["ok"])
        self.assertTrue(any("description" in err for err in result["errors"]))

    def test_placeholder_and_secret_detection_fails(self) -> None:
        tmp = self._copy_fixture()
        result = self._mutate_manifest(
            tmp, lambda d: d.__setitem__("description", "TODO replace /home/alice/secret"),
        )
        self.assertFalse(result["ok"])
        self.assertTrue(any("hygiene-privacy" in err for err in result["errors"]))
        self.assertNotIn("/home/alice", json.dumps(result))
        marker = "ghp_" + "synthetic" * 4
        result = self._mutate_manifest(tmp, lambda d: d.__setitem__("name", marker))
        self.assertFalse(result["ok"])
        self.assertNotIn(marker, json.dumps(result))


if __name__ == "__main__":
    unittest.main()
