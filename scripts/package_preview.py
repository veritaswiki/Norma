#!/usr/bin/env python3
"""Shared deterministic zipapp (.pyz) and MCPB packager for Norma v2 (Blood).

Uses only the Python standard library. Reads workspace version from
`workspace.blood` and `packages/*/package.blood` and locks `package.lock`.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import sys
import zipfile

TARGETS: dict[str, dict[str, str]] = {
    "linux-x86_64": {
        "system": "Linux",
        "machine": "x86_64",
        "label": "Linux x86-64",
        "blood_target": "x86_64-linux-gnu",
    },
    "darwin-arm64": {
        "system": "Darwin",
        "machine": "arm64",
        "label": "macOS Apple Silicon (arm64)",
        "blood_target": "aarch64-macos",
    },
}

MEMBER_RE = re.compile(r'"(packages/[A-Za-z0-9_]+)"')
VERSION_RE = re.compile(r'(?m)^\s*version:\s*"([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)"')


def read_workspace_version(repo_root: Path) -> str:
    ws_file = repo_root / "workspace.blood"
    if not ws_file.is_file():
        raise FileNotFoundError(f"workspace.blood not found in {repo_root}")
    members = MEMBER_RE.findall(ws_file.read_text(encoding="utf-8"))
    if not members:
        raise ValueError(f"no workspace members declared in {ws_file}")
    versions: set[str] = set()
    for rel in members:
        pkg_file = repo_root / rel / "package.blood"
        if not pkg_file.is_file():
            raise FileNotFoundError(f"missing package manifest: {pkg_file}")
        m = VERSION_RE.search(pkg_file.read_text(encoding="utf-8"))
        if not m:
            raise ValueError(f"missing version in {pkg_file}")
        versions.add(m.group(1))
    if len(versions) != 1:
        raise ValueError(f"workspace package versions disagree: {sorted(versions)}")
    return next(iter(versions))


def write_archive(out: Path, entries: dict[str, bytes]) -> tuple[str, Path, Path]:
    """Fix entry order, timestamp and executable bits for reproducible bundles."""
    out.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out, "w") as archive:
        for name in sorted(entries):
            info = zipfile.ZipInfo(name)
            if name in {"server/norma", "norma"}:
                info.create_system = 3
                info.external_attr = 0o100755 << 16
            archive.writestr(info, entries[name], zipfile.ZIP_DEFLATED, 9)

    digest = hashlib.sha256(out.read_bytes()).hexdigest()
    sha_path = out.with_name(out.name + ".sha256")
    sha_path.write_text(f"{digest}  {out.name}\n", encoding="utf-8")
    return digest, out, sha_path


def package_preview(
    repo_root: Path,
    target: str,
    binary_path: Path,
    output_path: Path | None = None,
    dependencies_path: Path | None = None,
    include_mcpb: bool = False,
) -> tuple[str, Path, Path]:
    if target not in TARGETS:
        raise ValueError(f"unsupported target {target!r}; expected one of {sorted(TARGETS)}")
    if not binary_path.is_file():
        raise FileNotFoundError(f"binary not found: {binary_path}")
    if binary_path.stat().st_size == 0:
        raise ValueError(f"binary is empty: {binary_path}")

    version = read_workspace_version(repo_root)
    out = output_path or repo_root / "target" / f"norma-{version}-{target}.pyz"
    if include_mcpb and out.suffix != ".pyz":
        raise ValueError("the preview output must use the .pyz extension")
    if include_mcpb and target != "linux-x86_64":
        raise ValueError("the native MCPB requires Linux x86-64")

    files: dict[str, Path] = {
        str(p.relative_to(repo_root)): p for p in sorted((repo_root / "licenses").glob("*.txt"))
    }
    for name in ("LICENSE", "NOTICE", "THIRD_PARTY.md", "package.lock"):
        p = repo_root / name
        if not p.is_file():
            raise FileNotFoundError(f"required license/manifest file missing: {p}")
        files[name] = p

    if dependencies_path is not None:
        if not dependencies_path.is_file():
            raise FileNotFoundError(f"dependencies file not found: {dependencies_path}")
        if b"\x1b" in dependencies_path.read_bytes():
            raise ValueError("dependencies.txt contains terminal escapes")
        files["dependencies.txt"] = dependencies_path

    files["norma"] = binary_path
    files["__main__.py"] = repo_root / "scripts" / "preview.py"

    target_payload = json.dumps(
        {"target": target, "version": version, **TARGETS[target]},
        indent=2,
        sort_keys=True,
    ).encode("utf-8") + b"\n"

    entries = {name: path.read_bytes() for name, path in files.items()}
    entries["target.json"] = target_payload
    if include_mcpb:
        manifest = (repo_root / "packaging/mcpb/manifest.json").read_bytes()
        if json.loads(manifest)["version"] != version:
            raise ValueError("MCPB manifest version differs from the workspace")
        binary = entries["norma"]
        if binary[:6] != b"\x7fELF\x02\x01" or binary[18:20] != b"\x3e\x00":
            raise ValueError("expected a little-endian x86-64 ELF executable")
        bundle = {k: v for k, v in entries.items() if k not in {"__main__.py", "target.json", "norma"}}
        bundle["manifest.json"] = manifest
        bundle["server/norma"] = binary
        digest, path, _ = write_archive(out.with_name(f"norma-{version}-linux-x64.mcpb"), bundle)
        print(digest, path)
    return write_archive(out, entries)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Assemble a deterministic Norma v2 preview .pyz archive and optional .mcpb bundle."
    )
    parser.add_argument(
        "--repo",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Path to repository root.",
    )
    parser.add_argument(
        "--target",
        required=True,
        choices=sorted(TARGETS),
        help="Target platform identifier.",
    )
    parser.add_argument(
        "--binary",
        required=True,
        type=Path,
        help="Path to the compiled norma executable.",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=None,
        help="Output .pyz path (default: target/norma-<version>-<target>.pyz).",
    )
    parser.add_argument(
        "--dependencies",
        type=Path,
        default=None,
        help="Optional path to Blood dependencies.txt.",
    )
    parser.add_argument("--mcpb", action="store_true", help="Also build the native Linux MCP bundle.")
    args = parser.parse_args(argv)

    digest, out, _ = package_preview(
        repo_root=args.repo.resolve(),
        target=args.target,
        binary_path=args.binary,
        output_path=args.output,
        dependencies_path=args.dependencies,
        include_mcpb=args.mcpb,
    )
    print(digest, out)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError) as exc:
        print(f"package_preview.py: {exc}", file=sys.stderr)
        sys.exit(1)
