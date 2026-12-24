#!/usr/bin/env python3
"""Unit and negative tests for scripts/check-release-parity.py."""

from __future__ import annotations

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
        for rel in (
            "Cargo.toml",
            "README.md",
            "README.zh-CN.md",
            "docs/linux-preview.md",
            "docs/preview-release.md",
            "docs/clients.md",
            "site/public/index.html",
        ):
            src = REPO_ROOT / rel
            dst = tmp / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
        return tmp

    def test_current_repo_passes(self) -> None:
        result = MOD.check_repo(REPO_ROOT)
        self.assertTrue(result["ok"], f"expected clean pass, got errors: {result['errors']}")
        self.assertIsNotNone(result["version"])
        self.assertIsNotNone(result["sha256"])

    def test_corrupted_site_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        original = site.read_text(encoding="utf-8")
        digest = MOD.SHA256_CMD_RE.search(original).group(1)
        bad_digest = ("0" if digest[0] != "0" else "1") + digest[1:]
        site.write_text(original.replace(digest, bad_digest, 1), encoding="utf-8")

        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("sha256-parity" in err for err in result["errors"]),
            f"expected sha256-parity error, got: {result['errors']}",
        )

    def test_corrupted_readme_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        readme = tmp / "README.md"
        original = readme.read_text(encoding="utf-8")
        digest = MOD.SHA256_CMD_RE.search(original).group(1)
        bad_digest = ("f" if digest[0] != "f" else "e") + digest[1:]
        readme.write_text(original.replace(digest, bad_digest, 1), encoding="utf-8")

        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("sha256-parity" in err for err in result["errors"]),
            f"expected sha256-parity error, got: {result['errors']}",
        )

    def test_corrupted_preview_release_sha256_fails(self) -> None:
        tmp = self._copy_fixture()
        doc = tmp / "docs/preview-release.md"
        original = doc.read_text(encoding="utf-8")
        digest = MOD.SHA256_CMD_RE.search(original).group(1)
        bad_digest = ("a" if digest[0] != "a" else "b") + digest[1:]
        doc.write_text(original.replace(digest, bad_digest, 1), encoding="utf-8")

        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("sha256-parity" in err for err in result["errors"]),
            f"expected sha256-parity error, got: {result['errors']}",
        )

    def test_version_mismatch_in_linux_preview_fails(self) -> None:
        tmp = self._copy_fixture()
        doc = tmp / "docs/linux-preview.md"
        original = doc.read_text(encoding="utf-8")
        version = MOD.parse_workspace_version(tmp / "Cargo.toml")
        doc.write_text(
            original.replace(f"norma-{version}-linux-x86_64.pyz", "norma-0.4.1-linux-x86_64.pyz", 1),
            encoding="utf-8",
        )

        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("docs/linux-preview.md" in err for err in result["errors"]),
            f"expected docs/linux-preview.md error, got: {result['errors']}",
        )

    def test_broken_internal_anchor_in_site_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        original = site.read_text(encoding="utf-8")
        site.write_text(original.replace('href="#install"', 'href="#does-not-exist"', 1), encoding="utf-8")

        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("site-links-integrity" in err for err in result["errors"]),
            f"expected site-links-integrity error, got: {result['errors']}",
        )

    def test_malformed_html_in_site_fails(self) -> None:
        tmp = self._copy_fixture()
        site = tmp / "site/public/index.html"
        original = site.read_text(encoding="utf-8")
        site.write_text(original.replace("</body>", "<div></body>", 1), encoding="utf-8")

        result = MOD.check_repo(tmp)
        self.assertFalse(result["ok"])
        self.assertTrue(
            any("site-html-integrity" in err for err in result["errors"]),
            f"expected site-html-integrity error, got: {result['errors']}",
        )


if __name__ == "__main__":
    unittest.main()
