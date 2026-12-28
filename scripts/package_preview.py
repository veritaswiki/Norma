#!/usr/bin/env python3
"""Shared deterministic zipapp (.pyz) packager for Norma preview releases.

Uses only the Python standard library. Builds zipapps for Linux x86-64 and macOS
Apple Silicon, optional native Linux MCP bundles, and SHA-256 sidecars.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys
import tomllib
import zipfile

TARGETS: dict[str, dict[str, str]] = {
    "linux-x86_64": {
        "system": "Linux",
        "machine": "x86_64",
        "label": "Linux x86-64",
        "rust_target": "x86_64-unknown-linux-gnu",
    },
    "darwin-arm64": {
        "system": "Darwin",
        "machine": "arm64",
        "label": "macOS Apple Silicon (arm64)",
        "rust_target": "aarch64-apple-darwin",
    },
}


def read_workspace_version(repo_root: Path) -> str:
    cargo_toml = repo_root / "Cargo.toml"
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    return str(data["workspace"]["package"]["version"])


def write_archive(out: Path, entries: dict[str, bytes]) -> tuple[str, Path, Path]:
    """Fix entry order, timestamp and executable bits for reproducible bundles."""
    out.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out, "w") as archive:
        for name in sorted(entries):
            info = zipfile.ZipInfo(name)
            if name == "server/norma":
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
    rust_doc_path: Path | None = None,
    require_rust_doc: bool = True,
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
    for name in ("LICENSE", "NOTICE", "THIRD_PARTY.md", "Cargo.lock"):
        p = repo_root / name
        if not p.is_file():
            raise FileNotFoundError(f"required license/manifest file missing: {p}")
        files[name] = p

    if rust_doc_path is not None and rust_doc_path.is_dir():
        copyright_html = rust_doc_path / "COPYRIGHT-library.html"
        if copyright_html.is_file():
            files["rust/" + str(copyright_html.relative_to(rust_doc_path))] = copyright_html
        licenses_dir = rust_doc_path / "licenses"
        if licenses_dir.is_dir():
            for p in sorted(licenses_dir.glob("*.txt")):
                files["rust/" + str(p.relative_to(rust_doc_path))] = p
    elif require_rust_doc:
        raise FileNotFoundError(
            f"Rust documentation directory not found: {rust_doc_path} "
            "(install component 'rust-docs' or pass --allow-missing-rust-doc)"
        )

    if dependencies_path is not None:
        if not dependencies_path.is_file():
            raise FileNotFoundError(f"dependencies file not found: {dependencies_path}")
        if b"\x1b" in dependencies_path.read_bytes():
            raise ValueError("dependencies.txt contains terminal escapes. Use cargo tree --color never.")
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
        description="Assemble a deterministic Norma preview .pyz archive and .pyz.sha256 file."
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
        help="Optional path to cargo tree dependencies.txt.",
    )
    parser.add_argument(
        "--rust-doc",
        type=Path,
        default=None,
        help="Path to $(rustc --print sysroot)/share/doc/rust.",
    )
    parser.add_argument(
        "--allow-missing-rust-doc",
        action="store_true",
        help="Allow packaging when rust-docs is not installed (e.g., prebuilt binary packaging).",
    )
    parser.add_argument("--mcpb", action="store_true", help="Also build the native Linux MCP bundle.")
    args = parser.parse_args(argv)

    digest, out, _ = package_preview(
        repo_root=args.repo.resolve(),
        target=args.target,
        binary_path=args.binary,
        output_path=args.output,
        dependencies_path=args.dependencies,
        rust_doc_path=args.rust_doc,
        require_rust_doc=not args.allow_missing_rust_doc,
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
