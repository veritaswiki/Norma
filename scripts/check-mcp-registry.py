#!/usr/bin/env python3
"""Deterministic validator for packaging/mcp-registry/server.json.

Checks selected MCP Registry fields (2025-12-11), exact version
parity with Cargo.toml, local stdio transport configuration, and absence of
placeholders, secrets, or private paths. Uses only the Python standard library.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import stat
import sys
import tomllib
import zipfile

EXPECTED_NAME = "io.github.veritaswiki/norma"
EXPECTED_REPO_URL = "https://github.com/veritaswiki/Norma"
SCHEMA_URL_RE = re.compile(
    r"^https://static\.modelcontextprotocol\.io/schemas/[0-9]{4}-[0-9]{2}-[0-9]{2}/server\.schema\.json$"
)
NAME_RE = re.compile(r"^[a-zA-Z0-9.-]+/[a-zA-Z0-9._-]+$")
EXACT_SEMVER_RE = re.compile(
    r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$"
)
SHA256_RE = re.compile(r"^[a-f0-9]{64}$")
SUPPORTED_REGISTRY_TYPES = frozenset({"npm", "pypi", "oci", "nuget", "mcpb", "cargo"})

FORBIDDEN_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("unresolved-placeholder", re.compile(r"\b(?:TODO|TBD|FIXME|REPLACE_ME|CHANGEME)\b")),
    ("template-placeholder", re.compile(r"\{\{[^}]+\}\}")),
    ("example-domain", re.compile(r"\b(?:example\.com|my-username)\b", re.IGNORECASE)),
    (
        "secret-token",
        re.compile(
            r"(?:ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|"
            r"sk-[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{10,}|"
            r"BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY)"
        ),
    ),
    (
        "private-local-path",
        re.compile(r"(?:/home/[A-Za-z0-9._-]+|/Users/[A-Za-z0-9._-]+|[A-Za-z]:\\Users\\)"),
    ),
]


def parse_workspace_version(cargo_toml: Path) -> str:
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    version = data.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(version, str) or not version:
        raise ValueError(f"missing [workspace.package].version in {cargo_toml}")
    return version


def check_bundle_contents(bundle: Path, repo_root: Path, digest: str) -> None:
    """Inspect the selected distribution without extracting or running it."""
    checksum = bundle.with_suffix(".mcpb.sha256").read_text(encoding="ascii")
    if checksum.split() != [digest, bundle.name]:
        raise ValueError("bundle checksum file does not match its bytes and filename")
    with zipfile.ZipFile(bundle) as archive:
        names = archive.namelist()
        source_files = {"manifest.json", "LICENSE", "NOTICE", "THIRD_PARTY.md", "Cargo.lock"}
        source_files.update(p.relative_to(repo_root).as_posix() for p in (repo_root / "licenses").glob("*.txt"))
        rust_licenses = {n for n in names if re.fullmatch(r"rust/licenses/[a-zA-Z0-9_.+-]+\.txt", n)}
        notices = rust_licenses | {"rust/COPYRIGHT-library.html", "dependencies.txt"}
        expected = source_files | notices | {"server/norma"}
        if not rust_licenses or len(names) != len(expected) or set(names) != expected:
            raise ValueError("missing, duplicate or unexpected file in native bundle")
        if any(stat.S_ISLNK(info.external_attr >> 16) for info in archive.infolist()):
            raise ValueError("native bundle contains a symlink")
        if any(archive.getinfo(name).file_size == 0 for name in notices):
            raise ValueError("empty dependency list or Rust notice")
        for name in sorted(source_files):
            source = repo_root / ("packaging/mcpb/manifest.json" if name == "manifest.json" else name)
            expected = source.read_bytes()
            if archive.getinfo(name).file_size != len(expected) or archive.read(name) != expected:
                raise ValueError(f"bundled {name} differs from the release source")
        executable = archive.getinfo("server/norma")
        if executable.external_attr >> 16 != 0o100755:
            raise ValueError("server/norma must be a regular executable with mode 0755")
        with archive.open(executable) as stream:
            header = stream.read(20)
        if header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\x3e\x00":
            raise ValueError("expected a little-endian x86-64 ELF executable")


def check_repo(repo_root: Path, bundle: Path | None = None) -> dict[str, object]:
    errors: list[str] = []
    checks: list[dict[str, object]] = []

    def record(name: str, ok: bool, detail: str) -> None:
        for label, pattern in FORBIDDEN_PATTERNS:
            if label in {"secret-token", "private-local-path"}:
                detail = pattern.sub("[redacted]", detail)
        checks.append({"name": name, "ok": ok, "detail": detail})
        if not ok:
            errors.append(f"{name}: {detail}")

    cargo_toml = repo_root / "Cargo.toml"
    if not cargo_toml.is_file():
        record("cargo-toml", False, "Cargo.toml not found")
        return {"ok": False, "version": None, "checks": checks, "errors": errors}

    try:
        cargo_version = parse_workspace_version(cargo_toml)
    except (ValueError, tomllib.TOMLDecodeError) as exc:
        record("cargo-toml", False, str(exc))
        return {"ok": False, "version": None, "checks": checks, "errors": errors}
    record("cargo-toml", True, f"workspace.package.version = {cargo_version}")

    manifest_path = repo_root / "packaging" / "mcp-registry" / "server.json"
    if not manifest_path.is_file():
        record("manifest-exists", False, "missing packaging/mcp-registry/server.json")
        return {"ok": False, "version": cargo_version, "checks": checks, "errors": errors}
    record("manifest-exists", True, "found packaging/mcp-registry/server.json")

    raw_text = manifest_path.read_text(encoding="utf-8")
    try:
        doc = json.loads(raw_text)
    except json.JSONDecodeError as exc:
        record("manifest-json", False, f"invalid JSON: {exc}")
        return {"ok": False, "version": cargo_version, "checks": checks, "errors": errors}

    if not isinstance(doc, dict):
        record("manifest-json", False, "top-level JSON value must be an object")
        return {"ok": False, "version": cargo_version, "checks": checks, "errors": errors}
    record("manifest-json", True, "valid JSON object")

    # 1. Required top-level fields.
    required_fields = ("$schema", "name", "description", "version", "repository", "packages")
    missing_fields = [f for f in required_fields if f not in doc]
    record(
        "required-fields",
        not missing_fields,
        "all required top-level fields present"
        if not missing_fields
        else f"missing required fields: {missing_fields}",
    )

    # 2. Schema URI.
    schema_uri = doc.get("$schema")
    schema_ok = isinstance(schema_uri, str) and bool(SCHEMA_URL_RE.match(schema_uri))
    record(
        "schema-uri",
        schema_ok,
        f"$schema = {schema_uri}" if schema_ok else f"invalid $schema URI: {schema_uri!r}",
    )

    # 3. Server name & length/pattern.
    name = doc.get("name")
    name_ok = (
        isinstance(name, str)
        and 3 <= len(name) <= 200
        and bool(NAME_RE.match(name))
        and name == EXPECTED_NAME
    )
    record(
        "server-name",
        name_ok,
        f"name = {name}" if name_ok else f"expected {EXPECTED_NAME!r}, got {name!r}",
    )

    # 4. Description length (official schema: 1..100 chars).
    description = doc.get("description")
    desc_ok = isinstance(description, str) and 1 <= len(description.strip()) <= 100
    record(
        "description",
        desc_ok,
        f"length={len(description)}"
        if isinstance(description, str) and desc_ok
        else f"description must be a non-empty string <= 100 chars (got {len(description) if isinstance(description, str) else type(description).__name__})",
    )

    # 5. Optional title length (1..100 chars).
    if "title" in doc:
        title = doc["title"]
        title_ok = isinstance(title, str) and 1 <= len(title.strip()) <= 100
        record(
            "title",
            title_ok,
            f"title = {title}" if title_ok else f"invalid title: {title!r}",
        )

    # 6. Top-level version exact semver and Cargo.toml parity.
    manifest_version = doc.get("version")
    ver_ok = (
        isinstance(manifest_version, str)
        and bool(EXACT_SEMVER_RE.match(manifest_version))
        and manifest_version == cargo_version
    )
    record(
        "version-parity",
        ver_ok,
        f"server.json version matches Cargo.toml ({cargo_version})"
        if ver_ok
        else f"version mismatch: server.json={manifest_version!r}, Cargo.toml={cargo_version!r}",
    )

    # 7. Repository metadata.
    repo = doc.get("repository")
    repo_ok = (
        isinstance(repo, dict)
        and repo.get("source") == "github"
        and repo.get("url") == EXPECTED_REPO_URL
    )
    record(
        "repository",
        repo_ok,
        f"github:{EXPECTED_REPO_URL}"
        if repo_ok
        else f"expected github repository {EXPECTED_REPO_URL!r}, got {repo!r}",
    )

    # 8. Packages & local stdio transport.
    packages = doc.get("packages")
    pkg_errors: list[str] = []
    if not isinstance(packages, list) or not packages:
        pkg_errors.append("packages must be a non-empty array")
    else:
        for idx, pkg in enumerate(packages):
            prefix = f"packages[{idx}]"
            if not isinstance(pkg, dict):
                pkg_errors.append(f"{prefix}: must be an object")
                continue
            reg_type = pkg.get("registryType")
            if not isinstance(reg_type, str) or reg_type not in SUPPORTED_REGISTRY_TYPES:
                pkg_errors.append(f"{prefix}.registryType invalid: {reg_type!r}")
            ident = pkg.get("identifier")
            if not isinstance(ident, str) or not ident.strip():
                pkg_errors.append(f"{prefix}.identifier must be a non-empty string")
            if reg_type == "mcpb":
                filename = f"norma-{cargo_version}-linux-x64.mcpb"
                url = f"{EXPECTED_REPO_URL}/releases/download/v{cargo_version}/{filename}"
                if ident != url:
                    pkg_errors.append(f"{prefix}.identifier must match the native bundle URL {url}")
                if "runtimeHint" in pkg or "packageArguments" in pkg:
                    pkg_errors.append(f"{prefix}: native MCPB launch settings belong in manifest.json")
            transport = pkg.get("transport")
            if not isinstance(transport, dict) or transport.get("type") != "stdio":
                pkg_errors.append(f"{prefix}.transport.type must be 'stdio', got {transport!r}")
            if "version" in pkg:
                pver = pkg["version"]
                if not isinstance(pver, str) or not EXACT_SEMVER_RE.match(pver) or pver != cargo_version:
                    pkg_errors.append(
                        f"{prefix}.version mismatch: {pver!r} != Cargo.toml {cargo_version!r}"
                    )
            if reg_type == "mcpb" or "fileSha256" in pkg:
                sha = pkg.get("fileSha256")
                if not isinstance(sha, str) or not SHA256_RE.match(sha):
                    pkg_errors.append(f"{prefix}.fileSha256 must be 64 lowercase hex chars, got {sha!r}")
            if "packageArguments" in pkg:
                pargs = pkg["packageArguments"]
                if not isinstance(pargs, list):
                    pkg_errors.append(f"{prefix}.packageArguments must be an array")
                else:
                    for aidx, arg in enumerate(pargs):
                        aprefix = f"{prefix}.packageArguments[{aidx}]"
                        if not isinstance(arg, dict):
                            pkg_errors.append(f"{aprefix}: must be an object")
                            continue
                        atype = arg.get("type")
                        if atype == "named":
                            if not isinstance(arg.get("name"), str) or not arg["name"]:
                                pkg_errors.append(f"{aprefix}: named argument requires non-empty name")
                        elif atype == "positional":
                            has_val = isinstance(arg.get("value"), str) and bool(arg["value"])
                            has_hint = isinstance(arg.get("valueHint"), str) and bool(arg["valueHint"])
                            if not (has_val or has_hint):
                                pkg_errors.append(
                                    f"{aprefix}: positional argument requires value or valueHint"
                                )
                        else:
                            pkg_errors.append(f"{aprefix}: invalid argument type {atype!r}")
            if "environmentVariables" in pkg:
                evars = pkg["environmentVariables"]
                if not isinstance(evars, list):
                    pkg_errors.append(f"{prefix}.environmentVariables must be an array")
                else:
                    for eidx, ev in enumerate(evars):
                        if not isinstance(ev, dict) or not isinstance(ev.get("name"), str) or not ev["name"]:
                            pkg_errors.append(
                                f"{prefix}.environmentVariables[{eidx}]: requires non-empty name"
                            )

    record(
        "packages-stdio",
        not pkg_errors,
        f"validated {len(packages) if isinstance(packages, list) else 0} stdio package(s)"
        if not pkg_errors
        else "; ".join(pkg_errors),
    )

    native = repo_root / "packaging/mcpb/manifest.json"
    try:
        manifest = json.loads(native.read_bytes())
        if not isinstance(manifest, dict) or manifest.get("version") != cargo_version:
            raise ValueError("native MCPB manifest version mismatch")
        record("mcpb-version", True, cargo_version)
    except (OSError, ValueError) as exc:
        record("mcpb-version", False, str(exc))
    else:
        server = manifest.get("server")
        config = manifest.get("user_config")
        directory = config.get("data_dir") if isinstance(config, dict) else None
        launch_ok = (
            isinstance(server, dict) and server.get("type") == "binary"
            and server.get("entry_point") == "server/norma"
            and server.get("mcp_config") == {
                "command": "${__dirname}/server/norma",
                "args": ["--data-dir", "${user_config.data_dir}", "mcp"],
            }
            and isinstance(directory, dict) and directory.get("type") == "directory"
            and directory.get("required") is True and "default" not in directory
        )
        record("mcpb-launch", launch_ok, "expected native stdio server and required private directory")

    if bundle is not None:
        try:
            digest = hashlib.sha256(bundle.read_bytes()).hexdigest()
            matches = any(
                isinstance(pkg, dict) and pkg.get("registryType") == "mcpb"
                and pkg.get("fileSha256") == digest
                and pkg.get("identifier") == f"{EXPECTED_REPO_URL}/releases/download/v{cargo_version}/{bundle.name}"
                for pkg in (packages if isinstance(packages, list) else [])
            )
            if not matches:
                raise ValueError("bundle name or digest differs from server.json")
            check_bundle_contents(bundle, repo_root, digest)
            record("mcpb-artifact", True, f"{bundle.name} sha256={digest}")
        except (OSError, ValueError, KeyError, RuntimeError, zipfile.BadZipFile) as exc:
            record("mcpb-artifact", False, str(exc))

    # 9. Hygiene scan across server.json and README.md (no placeholders, secrets, or private paths).
    hygiene_errors: list[str] = []
    scan_targets = [manifest_path]
    if native.is_file():
        scan_targets.append(native)
    readme_path = repo_root / "packaging" / "mcp-registry" / "README.md"
    if readme_path.is_file():
        scan_targets.append(readme_path)

    for target_file in scan_targets:
        text = target_file.read_text(encoding="utf-8")
        rel = target_file.relative_to(repo_root)
        for label, pattern in FORBIDDEN_PATTERNS:
            m = pattern.search(text)
            if m:
                hygiene_errors.append(f"{rel}: matched forbidden {label}")

    record(
        "hygiene-privacy",
        not hygiene_errors,
        f"scanned {len(scan_targets)} file(s): zero placeholders, secrets, or private paths"
        if not hygiene_errors
        else "; ".join(hygiene_errors),
    )

    return {
        "ok": not errors,
        "version": cargo_version,
        "checks": checks,
        "errors": errors,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Validate packaging/mcp-registry/server.json against MCP Registry schema and Cargo.toml."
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
    parser.add_argument("--bundle", type=Path, help="Verify the exact native .mcpb name and digest.")
    args = parser.parse_args(argv)

    result = check_repo(args.repo.resolve(), args.bundle)
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=False))
    else:
        for item in result["checks"]:
            status = "OK" if item["ok"] else "FAIL"
            print(f"[{status}] {item['name']}: {item['detail']}")
        verdict = "PASS" if result["ok"] else "FAIL"
        print(f"=== MCP Registry Check ({verdict}): {len(result['errors'])} error(s) ===")
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
