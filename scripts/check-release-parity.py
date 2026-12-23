#!/usr/bin/env python3
"""Deterministic release-parity and static-site integrity gate for Norma.

Checks version, Linux .pyz download URLs, SHA-256 digests, and key commands
across Cargo.toml, README.md, README.zh-CN.md, docs/linux-preview.md,
docs/preview-release.md, and site/public/index.html, plus HTML/link integrity
in site/public/index.html.
"""

from __future__ import annotations

import argparse
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import sys

PYZ_RE = re.compile(r"norma-([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)-linux-x86_64\.pyz")
SHA256_CMD_RE = re.compile(r'echo\s+"([0-9a-f]{64})\s+\$f"\s*\|\s*sha256sum\s+-c\s+-')
GITHUB_BLOB_RE = re.compile(r"^https://github\.com/veritaswiki/Norma/blob/main/([^#?]+)")

VOID_TAGS = frozenset(
    {
        "area",
        "base",
        "br",
        "col",
        "embed",
        "hr",
        "img",
        "input",
        "link",
        "meta",
        "param",
        "source",
        "track",
        "wbr",
    }
)


class SiteHTMLAuditor(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.stack: list[tuple[str, int]] = []
        self.errors: list[str] = []
        self.ids: set[str] = set()
        self.hrefs: list[tuple[int, str]] = []
        self.srcs: list[tuple[int, str]] = []
        self.seen_tags: set[str] = set()
        self.has_doctype = False

    def handle_decl(self, decl: str) -> None:
        if decl.strip().lower().startswith("doctype html"):
            self.has_doctype = True

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        line = self.getpos()[0]
        lower = tag.lower()
        self.seen_tags.add(lower)
        self._record_attrs(line, attrs)
        if lower not in VOID_TAGS:
            self.stack.append((lower, line))

    def handle_startendtag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        line = self.getpos()[0]
        self.seen_tags.add(tag.lower())
        self._record_attrs(line, attrs)

    def handle_endtag(self, tag: str) -> None:
        line = self.getpos()[0]
        lower = tag.lower()
        if lower in VOID_TAGS:
            return
        if not self.stack:
            self.errors.append(f"site/public/index.html:{line}: unexpected closing tag </{lower}>")
            return
        top, open_line = self.stack.pop()
        if top != lower:
            self.errors.append(
                f"site/public/index.html:{line}: mismatched closing tag </{lower}> for <{top}> opened at line {open_line}"
            )

    def _record_attrs(self, line: int, attrs: list[tuple[str, str | None]]) -> None:
        for key, val in attrs:
            k = key.lower()
            if k == "id":
                if val:
                    self.ids.add(val)
            elif k == "href":
                self.hrefs.append((line, "" if val is None else val.strip()))
            elif k == "src":
                self.srcs.append((line, "" if val is None else val.strip()))


def parse_workspace_version(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    in_ws_pkg = False
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        if line.startswith("["):
            in_ws_pkg = line == "[workspace.package]"
            continue
        if in_ws_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"$', line)
            if m:
                return m.group(1)
    raise ValueError(f"missing [workspace.package] version in {cargo_toml}")


def check_repo(repo_root: Path) -> dict[str, object]:
    errors: list[str] = []
    checks: list[dict[str, object]] = []

    def record(name: str, ok: bool, detail: str) -> None:
        checks.append({"name": name, "ok": ok, "detail": detail})
        if not ok:
            errors.append(f"{name}: {detail}")

    cargo_toml = repo_root / "Cargo.toml"
    if not cargo_toml.is_file():
        record("cargo-toml", False, "Cargo.toml not found")
        return {"ok": False, "version": None, "sha256": None, "checks": checks, "errors": errors}

    try:
        version = parse_workspace_version(cargo_toml)
    except ValueError as exc:
        record("cargo-toml", False, str(exc))
        return {"ok": False, "version": None, "sha256": None, "checks": checks, "errors": errors}

    record("cargo-toml", True, f"workspace.package.version = {version}")

    pyz_name = f"norma-{version}-linux-x86_64.pyz"
    tag_url = f"https://github.com/veritaswiki/Norma/releases/tag/v{version}"
    dl_url_var = f"https://github.com/veritaswiki/Norma/releases/download/v{version}/$f"

    files = {
        "README.md": repo_root / "README.md",
        "README.zh-CN.md": repo_root / "README.zh-CN.md",
        "docs/linux-preview.md": repo_root / "docs/linux-preview.md",
        "docs/preview-release.md": repo_root / "docs/preview-release.md",
        "site/public/index.html": repo_root / "site/public/index.html",
    }
    contents: dict[str, str] = {}
    for rel, path in files.items():
        if not path.is_file():
            record(f"exists:{rel}", False, f"missing required file {rel}")
        else:
            contents[rel] = path.read_text(encoding="utf-8")

    if len(contents) != len(files):
        return {"ok": False, "version": version, "sha256": None, "checks": checks, "errors": errors}

    # 1. Check .pyz version parity and release tag links across all five docs/site files.
    for rel, text in contents.items():
        found_versions = sorted(set(PYZ_RE.findall(text)))
        if found_versions != [version]:
            record(
                f"pyz-version:{rel}",
                False,
                f"expected only [{version}] in .pyz references, found {found_versions}",
            )
        else:
            record(f"pyz-version:{rel}", True, f"all .pyz references match {version}")

        if tag_url not in text:
            record(f"release-tag:{rel}", False, f"missing release tag URL {tag_url}")
        else:
            record(f"release-tag:{rel}", True, f"contains {tag_url}")

    # 2. Check one-liner download URL and SHA-256 parity across README.md, README.zh-CN.md,
    #    docs/preview-release.md, and site/public/index.html.
    sha_surfaces = (
        "README.md",
        "README.zh-CN.md",
        "docs/preview-release.md",
        "site/public/index.html",
    )
    digests: dict[str, str] = {}
    for rel in sha_surfaces:
        text = contents[rel]
        if f"f={pyz_name}" not in text or dl_url_var not in text:
            record(
                f"download-cmd:{rel}",
                False,
                f"missing one-liner download command for {pyz_name} ({dl_url_var})",
            )
        else:
            record(f"download-cmd:{rel}", True, f"download command matches {pyz_name}")

        matches = SHA256_CMD_RE.findall(text)
        unique_matches = sorted(set(matches))
        if len(unique_matches) != 1:
            record(
                f"sha256-extract:{rel}",
                False,
                f"expected 1 unique SHA-256 digest in download command, found {len(unique_matches)}",
            )
        else:
            digests[rel] = unique_matches[0]
            record(f"sha256-extract:{rel}", True, f"sha256={unique_matches[0][:12]}...")

    if len(digests) == len(sha_surfaces):
        unique_digests = sorted(set(digests.values()))
        if len(unique_digests) != 1:
            detail = ", ".join(f"{k}={v[:12]}..." for k, v in sorted(digests.items()))
            record("sha256-parity", False, f"mismatched SHA-256 digests across docs/site: {detail}")
            canonical_sha = None
        else:
            canonical_sha = unique_digests[0]
            record("sha256-parity", True, f"all {len(sha_surfaces)} surfaces share {canonical_sha}")
    else:
        canonical_sha = None

    # 3. Check key commands in docs/linux-preview.md and site/public/index.html.
    linux_doc = contents["docs/linux-preview.md"]
    required_linux_cmds = [
        f"sha256sum -c {pyz_name}.sha256 && python3 {pyz_name}",
        f"python3 {pyz_name} --install",
        f"python3 {pyz_name} --codex-add",
        f"python3 {pyz_name} --uninstall",
        f"bash scripts/test-preview.sh target/{pyz_name}",
    ]
    missing_linux = [cmd for cmd in required_linux_cmds if cmd not in linux_doc]
    record(
        "commands:docs/linux-preview.md",
        not missing_linux,
        "all key Linux preview commands present"
        if not missing_linux
        else f"missing commands: {missing_linux}",
    )

    site_html = contents["site/public/index.html"]
    required_site_cmds = [
        f"sha256sum -c {pyz_name}.sha256 &amp;&amp; python3 {pyz_name} --install",
        f"python3 {pyz_name} --codex-add &amp;&amp; codex mcp get norma-preview",
        f"python3 {pyz_name} --uninstall",
    ]
    missing_site = [cmd for cmd in required_site_cmds if cmd not in site_html]
    record(
        "commands:site/public/index.html",
        not missing_site,
        "all key site commands present"
        if not missing_site
        else f"missing commands: {missing_site}",
    )

    # 4. Audit site/public/index.html markup and link integrity.
    auditor = SiteHTMLAuditor()
    auditor.feed(site_html)
    auditor.close()

    html_errors = list(auditor.errors)
    if not auditor.has_doctype:
        html_errors.append("site/public/index.html: missing <!doctype html>")
    for required_tag in ("html", "head", "body"):
        if required_tag not in auditor.seen_tags:
            html_errors.append(f"site/public/index.html: missing <{required_tag}> tag")
    for unclosed_tag, open_line in auditor.stack:
        html_errors.append(
            f"site/public/index.html:{open_line}: unclosed tag <{unclosed_tag}>"
        )
    if re.search(r"\{\{[^}]+\}\}", site_html):
        html_errors.append("site/public/index.html: contains unresolved template placeholder {{...}}")
    record(
        "site-html-integrity",
        not html_errors,
        "balanced HTML markup and document structure"
        if not html_errors
        else "; ".join(html_errors[:5]),
    )

    link_errors: list[str] = []
    for line, href in auditor.hrefs:
        if not href:
            link_errors.append(f"line {line}: empty href")
        elif href.startswith("#"):
            target = href[1:]
            if target not in auditor.ids:
                link_errors.append(f"line {line}: broken internal anchor {href}")
        elif href.startswith("http://"):
            link_errors.append(f"line {line}: insecure http:// href {href}")
        else:
            m = GITHUB_BLOB_RE.match(href)
            if m:
                rel_target = m.group(1)
                if not (repo_root / rel_target).exists():
                    link_errors.append(f"line {line}: repo blob link target missing: {rel_target}")

    for line, src in auditor.srcs:
        if not src:
            link_errors.append(f"line {line}: empty src")
        elif src.startswith("http://"):
            link_errors.append(f"line {line}: insecure http:// src {src}")

    record(
        "site-links-integrity",
        not link_errors,
        f"verified {len(auditor.hrefs)} href(s) and {len(auditor.srcs)} src(s)"
        if not link_errors
        else "; ".join(link_errors[:5]),
    )

    return {
        "ok": not errors,
        "version": version,
        "sha256": canonical_sha,
        "checks": checks,
        "errors": errors,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify Norma release parity across Cargo.toml, READMEs, docs/linux-preview.md, docs/preview-release.md, and site/public/index.html."
    )
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path("."),
        help="Path to the Norma repository root (default: current directory).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON output.",
    )
    args = parser.parse_args(argv)

    result = check_repo(args.repo.resolve())
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=False))
    else:
        for item in result["checks"]:
            status = "OK" if item["ok"] else "FAIL"
            print(f"[{status}] {item['name']}: {item['detail']}")
        status_word = "PASS" if result["ok"] else "FAIL"
        print(
            f"=== Release Parity Gate ({status_word}): {len(result['errors'])} error(s) ==="
        )
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
