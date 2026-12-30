#!/usr/bin/env python3
"""Unit and negative tests for scripts/check-release-parity.py (Blood v2)."""

from __future__ import annotations

import hashlib
import importlib.util
from pathlib import Path
import shutil
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "check-release-parity.py"


def load_module():
    spec = importlib.util.spec_from_file_location("check_release_parity", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


MOD = load_module()


class ReleaseParityTests(unittest.TestCase):
    def _copy_fixture(self) -> Path:
        tmp = Path(tempfile.mkdtemp(prefix="norma-parity-test-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        rel_files = [
            "workspace.blood",
            "package.lock",
            "packages/norma_core/package.blood",
            "packages/norma_store/package.blood",
            "packages/norma_mcp/package.blood",
            "packages/norma_cli/package.blood",
            "packages/norma_eval/package.blood",
            "README.md",
            "README.zh-CN.md",
            "SECURITY.md",
            "ROADMAP.md",
            "docs/linux-preview.md",
            "docs/preview-release.md",
            "docs/clients.md",
            "docs/source-preview.md",
            "docs/mcp.md",
            "packaging/mcp-registry/server.json",
            "site/public/index.html",
        ]
        for rel in rel_files:
            src = REPO_ROOT / rel
            dst = tmp / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
        return tmp

    def test_current_repo_passes(self) -> None:
        result = MOD.check_repo(REPO_ROOT)
        self.assertTrue(result["ok"], f"expected clean pass, got errors: {result['errors']}")
        self.assertEqual(result["workspace_version"], "2.0.0")
        self.assertIsNotNone(result["version"])
        self.assertIsNotNone(result["sha256"])
        self.assertIsNotNone(result["darwin_sha256"])

    def test_project_overview_precedes_illustrative_example(self) -> None:
        site = (REPO_ROOT / "site/public/index.html").read_text(encoding="utf-8")
        hero_start = site.index('<section class="hero project-hero"')
        hero_end = site.index("</section>", hero_start)
        hero = site[hero_start:hero_end]
        self.assertIn("Causal memory", hero)
        self.assertIn("CAUSAL MERKLE-DAG", hero)
        self.assertIn("NORM/2", hero)
        self.assertNotIn("8080", hero)
        self.assertNotIn("svc:api.port", hero)
        self.assertLess(site.index('id="why"'), site.index('id="architecture"'))
        self.assertLess(site.index('id="architecture"'), site.index('id="current"'))
        self.assertLess(site.index('id="current"'), site.index('id="demo"'))
        self.assertIn('https://norma.wiki/assets/norma-social-v2.png', site)
        self.assertTrue((REPO_ROOT / "site/public/assets/norma-social-v2.png").is_file())

    def test_workspace_package_version_drift_fails(self) -> None:
        tmp = self._copy_fixture()
        pkg = tmp / "packages/norma_cli/package.blood"
        pkg.write_text(pkg.read_text(encoding="utf-8").replace('"2.0.0"', '"2.0.1"', 1), encoding="utf-8")
        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(any("workspace-blood" in e for e in result["errors"]))

    def test_bundle_checksum_drift_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        text = site.read_text()
        digest = MOD.MCPB_SHA_RE.search(text).group(2)
        site.write_text(text.replace(digest, "0" * 64, 1))
        self.assertTrue(any("mcpb-parity" in e for e in MOD.check_repo(tmp)["errors"]))

    def test_missing_macos_checksum_command_fails(self) -> None:
        tmp = self._copy_fixture()
        guide = tmp / "docs/linux-preview.md"
        guide.write_text(guide.read_text().replace("shasum -a 256 -c", "shasum -a 1 -c"))
        self.assertTrue(any("commands:macos" in e for e in MOD.check_repo(tmp)["errors"]))

    def test_darwin_checksum_drift_fails(self) -> None:
        tmp = self._copy_fixture()
        readme = tmp / "README.zh-CN.md"
        text = readme.read_text()
        digest = MOD.DARWIN_SHA_RE.search(text).group(2)
        readme.write_text(text.replace(digest, "0" * 64, 1))
        result = MOD.check_repo(tmp)
        self.assertTrue(any("darwin-sha256-parity" in e for e in result["errors"]))

    def test_darwin_version_drift_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        site.write_text(MOD.DARWIN_PYZ_RE.sub("norma-0.0.1-darwin-arm64.pyz", site.read_text(), count=1))
        result = MOD.check_repo(tmp)
        self.assertTrue(any("darwin-package:site" in e for e in result["errors"]))

    def test_wrong_artifact_and_missing_sidecar_fail(self) -> None:
        tmp = self._copy_fixture()
        version = MOD.check_repo(tmp)["version"]
        pyz = tmp / f"norma-{version}-linux-x86_64.pyz"
        pyz.write_bytes(b"unexpected")
        digest = hashlib.sha256(pyz.read_bytes()).hexdigest()
        pyz.with_suffix(".pyz.sha256").write_text(f"{digest}  {pyz.name}\n")
        (tmp / f"norma-{version}-darwin-arm64.pyz").write_bytes(b"no checksum")
        result = MOD.check_repo(tmp, tmp)
        for target in ("linux-x86_64", "darwin-arm64", "linux-x64-mcpb"):
            self.assertTrue(any(f"artifact:{target}" in e for e in result["errors"]))

    def test_verified_artifacts_require_correct_filename_in_checksum(self) -> None:
        tmp = self._copy_fixture()
        metadata = MOD.check_repo(tmp)
        for target, key in (("linux-x86_64", "sha256"), ("darwin-arm64", "darwin_sha256")):
            pyz = tmp / f"norma-{metadata['version']}-{target}.pyz"
            pyz.write_bytes(target.encode())
            digest = hashlib.sha256(pyz.read_bytes()).hexdigest()
            pyz.with_suffix(".pyz.sha256").write_text(f"{digest}  {pyz.name}\n")
            for name in ("README.md", "README.zh-CN.md", "docs/preview-release.md", "site/public/index.html"):
                path = tmp / name
                path.write_text(path.read_text().replace(metadata[key], digest))
        bundle = tmp / f"norma-{metadata['version']}-linux-x64.mcpb"
        bundle.write_bytes(b"native bundle")
        digest = hashlib.sha256(bundle.read_bytes()).hexdigest()
        bundle.with_suffix(".mcpb.sha256").write_text(f"{digest}  {bundle.name}\n")
        for name in ("site/public/index.html", "packaging/mcp-registry/server.json"):
            path = tmp / name
            path.write_text(path.read_text().replace(metadata["mcpb_sha256"], digest))
        verified = MOD.check_repo(tmp, tmp)
        self.assertTrue(verified["ok"], verified["errors"])
        bundle.write_bytes(b"modified bundle")
        errors = MOD.check_repo(tmp, tmp)["errors"]
        self.assertEqual(len(errors), 1)
        self.assertIn("artifact:linux-x64-mcpb", errors[0])
        bundle.write_bytes(b"native bundle")
        sidecar = next(tmp.glob("*-darwin-arm64.pyz.sha256"))
        sidecar.write_text(sidecar.read_text().replace("darwin-arm64", "linux-x86_64"))
        errors = MOD.check_repo(tmp, tmp)["errors"]
        self.assertEqual(len(errors), 1)
        self.assertIn("artifact:darwin-arm64", errors[0])

    def test_corrupted_site_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        original = site.read_text(encoding="utf-8")
        digest = MOD.SHA256_CMD_RE.search(original).group(1)
        bad_digest = ("0" if digest[0] != "0" else "1") + digest[1:]
        site.write_text(original.replace(digest, bad_digest, 1), encoding="utf-8")
        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(any("sha256-parity" in err for err in result["errors"]))

    def test_corrupted_readme_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        readme = tmp / "README.md"
        original = readme.read_text(encoding="utf-8")
        digest = MOD.SHA256_CMD_RE.search(original).group(1)
        bad_digest = ("f" if digest[0] != "f" else "e") + digest[1:]
        readme.write_text(original.replace(digest, bad_digest, 1), encoding="utf-8")
        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(any("sha256-parity" in err for err in result["errors"]))

    def test_corrupted_preview_release_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        doc = tmp / "docs/preview-release.md"
        original = doc.read_text(encoding="utf-8")
        digest = MOD.SHA256_CMD_RE.search(original).group(1)
        bad_digest = ("a" if digest[0] != "a" else "b") + digest[1:]
        doc.write_text(original.replace(digest, bad_digest, 1), encoding="utf-8")
        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(any("sha256-parity" in err for err in result["errors"]))

    def test_version_mismatch_in_linux_preview_fails(self) -> None:
        tmp = self._copy_fixture()
        doc = tmp / "docs/linux-preview.md"
        original = doc.read_text(encoding="utf-8")
        version = MOD.check_repo(tmp)["version"]
        doc.write_text(
            original.replace(f"norma-{version}-linux-x86_64.pyz", "norma-0.4.1-linux-x86_64.pyz", 1),
            encoding="utf-8",
        )
        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(any("docs/linux-preview.md" in err for err in result["errors"]))

    def test_broken_internal_anchor_in_site_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        original = site.read_text(encoding="utf-8")
        site.write_text(original.replace('href="#install"', 'href="#does-not-exist"', 1), encoding="utf-8")
        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(any("site-links-integrity" in err for err in result["errors"]))

    def test_malformed_html_in_site_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        original = site.read_text(encoding="utf-8")
        site.write_text(original.replace("</body>", "<div></body>", 1), encoding="utf-8")
        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(any("site-html-integrity" in err for err in result["errors"]))


if __name__ == "__main__":
    unittest.main()
