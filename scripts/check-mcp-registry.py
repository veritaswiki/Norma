#!/usr/bin/env python3
"""Deterministic validator for packaging/mcp-registry/server.json and Blood v2 MCPB bundles.

Checks MCP Registry fields (2025-12-11), Blood workspace (`workspace.blood`,
`packages/*/package.blood`, `package.lock`) consistency, local stdio transport
configuration, v2 4-tool parity, and absence of placeholders, secrets, or private paths.
Uses only the Python standard library.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import stat
import sys
import zipfile

if __name__ == "__main__" and not __package__:
    from package_preview import TARGETS, check_executable_header, locked_dependencies
else:
    from scripts.package_preview import TARGETS, check_executable_header, locked_dependencies

EXPECTED_NAME = "io.github.veritaswiki/norma"
EXPECTED_REPO_URL = "https://github.com/veritaswiki/Norma"
V2_MCP_TOOLS = frozenset({"mem_claim", "mem_project", "mem_deref", "mem_inspect"})
SCHEMA_URL_RE = re.compile(
    r"^https://static\.modelcontextprotocol\.io/schemas/[0-9]{4}-[0-9]{2}-[0-9]{2}/server\.schema\.json$"
)
NAME_RE = re.compile(r"^[a-zA-Z0-9.-]+/[a-zA-Z0-9._-]+$")
EXACT_SEMVER_RE = re.compile(
    r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$"
)
SEMVER_CORE_RE = re.compile(r"^([0-9]+)\.([0-9]+)\.([0-9]+)")
SHA256_RE = re.compile(r"^[a-f0-9]{64}$")
MEMBER_RE = re.compile(r'"(packages/[A-Za-z0-9_]+)"')
PKG_VERSION_RE = re.compile(r'(?m)^\s*version:\s*"([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)"')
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


def semver_tuple(ver: str) -> tuple[int, int, int]:
    m = SEMVER_CORE_RE.match(ver)
    if not m:
        raise ValueError(f"invalid semver: {ver!r}")
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def parse_workspace_version(repo_root: Path) -> str:
    ws_path = repo_root / "workspace.blood"
    if not ws_path.is_file():
        raise ValueError("workspace.blood not found")
    members = MEMBER_RE.findall(ws_path.read_text(encoding="utf-8"))
    if not members:
        raise ValueError("workspace.blood lists no members")
    versions: set[str] = set()
    for rel in members:
        mf = repo_root / rel / "package.blood"
        if not mf.is_file():
            raise ValueError(f"missing {rel}/package.blood")
        m = PKG_VERSION_RE.search(mf.read_text(encoding="utf-8"))
        if not m:
            raise ValueError(f"missing version in {rel}/package.blood")
        versions.add(m.group(1))
    if len(versions) != 1:
        raise ValueError(f"package.blood versions disagree: {sorted(versions)}")
    if not (repo_root / "package.lock").is_file():
        raise ValueError("missing package.lock")
    return next(iter(versions))


def check_bundle_contents(bundle: Path, repo_root: Path, digest: str) -> None:
    """Inspect the selected Blood native MCPB distribution without running it."""
    checksum = bundle.with_suffix(".mcpb.sha256").read_text(encoding="ascii")
    if checksum.split() != [digest, bundle.name]:
        raise ValueError("bundle checksum file does not match its bytes and filename")
    with zipfile.ZipFile(bundle) as archive:
        names = archive.namelist()
        source_files = {"manifest.json", "LICENSE", "NOTICE", "THIRD_PARTY.md", "package.lock"}
        source_files.update(p.relative_to(repo_root).as_posix() for p in (repo_root / "licenses").glob("*.txt"))
        notices = {"dependencies.txt"}
        expected = source_files | notices | {"server/norma"}
        if len(names) != len(expected) or set(names) != expected:
            raise ValueError("missing, duplicate or unexpected file in native bundle")
        if any(stat.S_ISLNK(info.external_attr >> 16) for info in archive.infolist()):
            raise ValueError("native bundle contains a symlink")
        if any(archive.getinfo(name).file_size == 0 for name in notices):
            raise ValueError("empty dependency list in native bundle")
        for name in sorted(source_files):
            source = repo_root / ("packaging/mcpb/manifest.json" if name == "manifest.json" else name)
            expected_bytes = source.read_bytes()
            if archive.getinfo(name).file_size != len(expected_bytes) or archive.read(name) != expected_bytes:
                raise ValueError(f"bundled {name} differs from the release source")
        executable = archive.getinfo("server/norma")
        if executable.external_attr >> 16 != 0o100755:
            raise ValueError("server/norma must be a regular executable with mode 0755")
        with archive.open(executable) as stream:
            check_executable_header("linux-x86_64", stream.read(64))


def check_candidate_pair(bundle: Path, repo_root: Path, version: str) -> str:
    """Validate local Linux artifacts before a release URL or public digest exists."""
    if bundle.name != f"norma-{version}-linux-x64.mcpb":
        raise ValueError("candidate filename must match the workspace version and platform")
    digest = hashlib.sha256(bundle.read_bytes()).hexdigest()
    check_bundle_contents(bundle, repo_root, digest)
    pyz = bundle.with_name(f"norma-{version}-linux-x86_64.pyz")
    pyz_digest = hashlib.sha256(pyz.read_bytes()).hexdigest()
    if pyz.with_suffix(".pyz.sha256").read_text(encoding="ascii").split() != [pyz_digest, pyz.name]:
        raise ValueError("zipapp checksum file does not match its bytes and filename")
    with zipfile.ZipFile(bundle) as native, zipfile.ZipFile(pyz) as preview:
        common = set(native.namelist()) - {"manifest.json", "server/norma"}
        expected = common | {"target.json", "__main__.py", "norma"}
        if sorted(preview.namelist()) != sorted(expected):
            raise ValueError("missing, duplicate or unexpected file in zipapp")
        if any(stat.S_ISLNK(entry.external_attr >> 16) for entry in preview.infolist()):
            raise ValueError("zipapp contains a symlink")
        metadata = json.loads(preview.read("target.json"))
        target = {"target": "linux-x86_64", "version": version, **TARGETS["linux-x86_64"]}
        if metadata != target:
            raise ValueError("zipapp target metadata differs from the workspace or platform")
        if native.read("dependencies.txt") != locked_dependencies(repo_root, version):
            raise ValueError("candidate dependencies differ from package.lock")
        if preview.read("__main__.py") != (repo_root / "scripts/preview.py").read_bytes():
            raise ValueError("zipapp installer differs from the release source")
        if preview.getinfo("norma").external_attr >> 16 != 0o100755:
            raise ValueError("zipapp norma must be a regular executable with mode 0755")
        for dst in sorted(common | {"norma"}):
            src = "server/norma" if dst == "norma" else dst
            if native.getinfo(src).file_size != preview.getinfo(dst).file_size or native.read(src) != preview.read(dst):
                raise ValueError(f"candidate archives disagree on {dst}")
    return f"{bundle.name} sha256={digest}, {pyz.name} sha256={pyz_digest}"


def check_repo(
    repo_root: Path,
    bundle: Path | None = None,
    require_workspace_match: bool = False,
    *,
    candidate_bundle: Path | None = None,
) -> dict[str, object]:
    errors: list[str] = []
    checks: list[dict[str, object]] = []

    def record(name: str, ok: bool, detail: str) -> None:
        for label, pattern in FORBIDDEN_PATTERNS:
            if label in {"secret-token", "private-local-path"}:
                detail = pattern.sub("[redacted]", detail)
        checks.append({"name": name, "ok": ok, "detail": detail})
        if not ok:
            errors.append(f"{name}: {detail}")

    try:
        workspace_version = parse_workspace_version(repo_root)
    except ValueError as exc:
        record("workspace-blood", False, str(exc))
        return {"ok": False, "version": None, "workspace_version": None, "checks": checks, "errors": errors}
    record("workspace-blood", True, f"workspace.blood + package.lock version = {workspace_version}")

    manifest_path = repo_root / "packaging" / "mcp-registry" / "server.json"
    if not manifest_path.is_file():
        record("manifest-exists", False, "missing packaging/mcp-registry/server.json")
        return {"ok": False, "version": None, "workspace_version": workspace_version, "checks": checks, "errors": errors}
    record("manifest-exists", True, "found packaging/mcp-registry/server.json")

    raw_text = manifest_path.read_text(encoding="utf-8")
    try:
        doc = json.loads(raw_text)
    except json.JSONDecodeError as exc:
        record("manifest-json", False, f"invalid JSON: {exc}")
        return {"ok": False, "version": None, "workspace_version": workspace_version, "checks": checks, "errors": errors}
    if not isinstance(doc, dict):
        record("manifest-json", False, "top-level JSON value must be an object")
        return {"ok": False, "version": None, "workspace_version": workspace_version, "checks": checks, "errors": errors}
    record("manifest-json", True, "valid JSON object")

    required_fields = ("$schema", "name", "description", "version", "repository", "packages")
    missing_fields = [f for f in required_fields if f not in doc]
    record(
        "required-fields",
        not missing_fields,
        "all required top-level fields present" if not missing_fields else f"missing required fields: {missing_fields}",
    )

    schema_uri = doc.get("$schema")
    schema_ok = isinstance(schema_uri, str) and bool(SCHEMA_URL_RE.match(schema_uri))
    record("schema-uri", schema_ok, f"$schema = {schema_uri}" if schema_ok else f"invalid $schema URI: {schema_uri!r}")

    name = doc.get("name")
    name_ok = isinstance(name, str) and 3 <= len(name) <= 200 and bool(NAME_RE.match(name)) and name == EXPECTED_NAME
    record("server-name", name_ok, f"name = {name}" if name_ok else f"expected {EXPECTED_NAME!r}, got {name!r}")

    description = doc.get("description")
    desc_ok = isinstance(description, str) and 1 <= len(description.strip()) <= 100
    record(
        "description",
        desc_ok,
        f"length={len(description)}" if isinstance(description, str) and desc_ok else "description must be 1..100 chars",
    )

    if "title" in doc:
        title = doc["title"]
        title_ok = isinstance(title, str) and 1 <= len(title.strip()) <= 100
        record("title", title_ok, f"title = {title}" if title_ok else f"invalid title: {title!r}")

    manifest_version = doc.get("version")
    ver_ok = isinstance(manifest_version, str) and bool(EXACT_SEMVER_RE.match(manifest_version))
    if ver_ok:
        if require_workspace_match:
            ver_ok = manifest_version == workspace_version
        else:
            ver_ok = semver_tuple(manifest_version) <= semver_tuple(workspace_version)
    record(
        "version-parity",
        ver_ok,
        f"server.json={manifest_version} workspace={workspace_version}"
        if ver_ok
        else f"version mismatch: server.json={manifest_version!r}, workspace={workspace_version!r}",
    )
    release_version = manifest_version if isinstance(manifest_version, str) else workspace_version

    repo = doc.get("repository")
    repo_ok = isinstance(repo, dict) and repo.get("source") == "github" and repo.get("url") == EXPECTED_REPO_URL
    record("repository", repo_ok, f"github:{EXPECTED_REPO_URL}" if repo_ok else f"invalid repository: {repo!r}")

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
                filename = f"norma-{release_version}-linux-x64.mcpb"
                url = f"{EXPECTED_REPO_URL}/releases/download/v{release_version}/{filename}"
                if ident != url:
                    pkg_errors.append(f"{prefix}.identifier must match the native bundle URL {url}")
                if "runtimeHint" in pkg or "packageArguments" in pkg:
                    pkg_errors.append(f"{prefix}: native MCPB launch settings belong in manifest.json")
            transport = pkg.get("transport")
            if not isinstance(transport, dict) or transport.get("type") != "stdio":
                pkg_errors.append(f"{prefix}.transport.type must be 'stdio', got {transport!r}")
            if "version" in pkg:
                pver = pkg["version"]
                if not isinstance(pver, str) or not EXACT_SEMVER_RE.match(pver) or pver != release_version:
                    pkg_errors.append(f"{prefix}.version mismatch: {pver!r} != server.json {release_version!r}")
            if reg_type == "mcpb" or "fileSha256" in pkg:
                sha = pkg.get("fileSha256")
                if not isinstance(sha, str) or not SHA256_RE.match(sha):
                    pkg_errors.append(f"{prefix}.fileSha256 must be 64 lowercase hex chars, got {sha!r}")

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
        mcpb_version = manifest.get("version") if isinstance(manifest, dict) else None
        if not isinstance(mcpb_version, str) or mcpb_version != workspace_version:
            raise ValueError(
                f"native MCPB manifest version mismatch: {mcpb_version!r} != workspace {workspace_version!r}"
            )
        if (require_workspace_match or bundle is not None) and mcpb_version != release_version:
            raise ValueError(
                f"native MCPB manifest version mismatch: {mcpb_version!r} != server.json {release_version!r}"
            )
        record("mcpb-version", True, mcpb_version)
    except (OSError, ValueError) as exc:
        record("mcpb-version", False, str(exc))
    else:
        server = manifest.get("server")
        config = manifest.get("user_config")
        directory = config.get("data_dir") if isinstance(config, dict) else None
        launch_ok = (
            isinstance(server, dict)
            and server.get("type") == "binary"
            and server.get("entry_point") == "server/norma"
            and server.get("mcp_config")
            == {
                "command": "${__dirname}/server/norma",
                "args": ["--data-dir", "${user_config.data_dir}", "mcp"],
            }
            and isinstance(directory, dict)
            and directory.get("type") == "directory"
            and directory.get("required") is True
            and "default" not in directory
        )
        record("mcpb-launch", launch_ok, "expected native stdio server and required private directory")
        if semver_tuple(mcpb_version) >= (2, 0, 0):
            declared = manifest.get("tools")
            tools_ok = (
                isinstance(declared, list) and len(declared) == len(V2_MCP_TOOLS)
                and all(isinstance(t, dict) and isinstance(t.get("name"), str)
                        and isinstance(t.get("description"), str) and t["description"].strip() for t in declared)
                and {t["name"] for t in declared} == V2_MCP_TOOLS
            )
            record(
                "mcpb-v2-tools",
                tools_ok,
                f"expected exactly one description for each of {sorted(V2_MCP_TOOLS)}",
            )

    if candidate_bundle is not None:
        try:
            detail = check_candidate_pair(candidate_bundle, repo_root, workspace_version)
            record("candidate-artifacts", True, detail)
        except (OSError, ValueError, KeyError, RuntimeError, zipfile.BadZipFile) as exc:
            record("candidate-artifacts", False, str(exc))

    if bundle is not None:
        try:
            digest = hashlib.sha256(bundle.read_bytes()).hexdigest()
            matches = any(
                isinstance(pkg, dict)
                and pkg.get("registryType") == "mcpb"
                and pkg.get("fileSha256") == digest
                and pkg.get("identifier") == f"{EXPECTED_REPO_URL}/releases/download/v{release_version}/{bundle.name}"
                for pkg in (packages if isinstance(packages, list) else [])
            )
            if not matches:
                raise ValueError("bundle name or digest differs from server.json")
            check_bundle_contents(bundle, repo_root, digest)
            record("mcpb-artifact", True, f"{bundle.name} sha256={digest}")
        except (OSError, ValueError, KeyError, RuntimeError, zipfile.BadZipFile) as exc:
            record("mcpb-artifact", False, str(exc))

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
            if pattern.search(text):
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
        "version": release_version,
        "workspace_version": workspace_version,
        "checks": checks,
        "errors": errors,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Validate packaging/mcp-registry/server.json against MCP Registry schema and Blood workspace."
    )
    parser.add_argument("--repo", type=Path, default=Path("."), help="Path to the Norma repository root.")
    parser.add_argument("--json", action="store_true", help="Emit machine-readable JSON output.")
    artifact = parser.add_mutually_exclusive_group()
    artifact.add_argument("--bundle", type=Path, help="Verify a published MCPB against server.json.")
    artifact.add_argument("--candidate-bundle", type=Path,
                          help="Check a workspace MCPB, sibling Linux zipapp and both .sha256 files before publication.")
    parser.add_argument(
        "--require-workspace-match",
        action="store_true",
        help="Require server.json version to equal Blood workspace version.",
    )
    args = parser.parse_args(argv)

    result = check_repo(args.repo.resolve(), args.bundle, args.require_workspace_match,
                        candidate_bundle=args.candidate_bundle)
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
