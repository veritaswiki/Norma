#!/usr/bin/env python3
"""Unified tiered verification CLI for Norma (l0 | l1 | l2 | l3)."""

from __future__ import annotations

import argparse
from collections.abc import Callable
from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

REPO_ROOT = Path(__file__).resolve().parent.parent
TIERS = ("l0", "l1", "l2", "l3")
# Monotonic decreasing warning ratchet for scripts/check-rust-l1.sh (only tighten, never raise).
RUST_L1_MAX_WARNINGS = 0
RUST_L1_SUMMARY_RE = re.compile(r"Rust L1 Security Gate Summary:\s*(\d+)\s+error\(s\),\s*(\d+)\s+warning\(s\)")
SCHEMA_TOOL_CONST_RE = re.compile(
    r'pub\s+const\s+TOOL_MEM_[A-Z0-9_]+\s*:\s*&str\s*=\s*"(mem_[a-z0-9_]+)"\s*;'
)
DOC_MEM_IDENT_RE = re.compile(r"\bmem_[A-Za-z0-9_]+\b")


@dataclass(frozen=True)
class CheckSpec:
    name: str
    tier: str
    cmd: list[str] = field(default_factory=list)
    fn: Callable[[Path], tuple[bool, str]] | None = None
    needs_norma_bin: bool = False
    max_warnings: int | None = None


def check_mcp_docs_subset(repo_root: Path) -> tuple[bool, str]:
    schemas_path = repo_root / "crates" / "norma-server" / "src" / "schemas.rs"
    mcp_doc_path = repo_root / "docs" / "mcp.md"
    if not schemas_path.is_file():
        return False, f"missing schema SSOT: {schemas_path.relative_to(repo_root)}"
    if not mcp_doc_path.is_file():
        return False, f"missing MCP doc: {mcp_doc_path.relative_to(repo_root)}"
    exported = set(SCHEMA_TOOL_CONST_RE.findall(schemas_path.read_text(encoding="utf-8")))
    if not exported:
        return False, "no exported TOOL_MEM_* constants found in crates/norma-server/src/schemas.rs"
    documented = set(DOC_MEM_IDENT_RE.findall(mcp_doc_path.read_text(encoding="utf-8")))
    unknown = sorted(documented - exported)
    if unknown:
        return (
            False,
            f"unknown MCP tool(s) in docs/mcp.md not exported by schemas.rs: {', '.join(unknown)}",
        )
    return True, f"ok=True, documented={len(documented)}, exported={len(exported)}"


def build_plan(tier: str, repo_root: Path, include_perf: bool) -> list[CheckSpec]:
    tier_idx = TIERS.index(tier)
    norma_bin = str(repo_root / "target" / "release" / "norma")
    eval_bin = str(repo_root / "target" / "release" / "norma-eval")

    plan: list[CheckSpec] = [
        CheckSpec("cargo-fmt", "l0", ["cargo", "fmt", "--all", "--", "--check"]),
        CheckSpec("arch-check", "l0", ["bash", "scripts/arch-check.sh"]),
        CheckSpec(
            "rust-l1",
            "l0",
            ["bash", "scripts/check-rust-l1.sh", "crates"],
            max_warnings=RUST_L1_MAX_WARNINGS,
        ),
        CheckSpec("rust-l1-self-test", "l0", ["bash", "scripts/check-rust-l1.sh", "--self-test"]),
        CheckSpec(
            "release-parity",
            "l0",
            [sys.executable, "-B", "scripts/check-release-parity.py", "--repo", ".", "--json"],
        ),
        CheckSpec(
            "release-parity-tests",
            "l0",
            [
                sys.executable, "-B", "-m", "unittest",
                "scripts/test_release_parity.py", "scripts/test_macos_uuid.py",
            ],
        ),
        CheckSpec(
            "mcp-registry",
            "l0",
            [sys.executable, "-B", "scripts/check-mcp-registry.py", "--repo", ".", "--json"],
        ),
        CheckSpec(
            "mcp-registry-tests",
            "l0",
            [sys.executable, "-B", "-m", "unittest", "scripts/test_mcp_registry.py"],
        ),
        CheckSpec("mcp-docs-subset", "l0", fn=check_mcp_docs_subset),
    ]

    if tier_idx >= 1:
        plan.extend(
            [
                CheckSpec(
                    "cargo-clippy",
                    "l1",
                    [
                        "cargo",
                        "clippy",
                        "--locked",
                        "--workspace",
                        "--all-targets",
                        "--",
                        "-D",
                        "warnings",
                    ],
                ),
                CheckSpec(
                    "cargo-test-prod",
                    "l1",
                    ["cargo", "test", "--locked", "--workspace", "--exclude", "norma-eval"],
                ),
            ]
        )

    if tier_idx >= 2:
        plan.extend(
            [
                CheckSpec(
                    "cargo-build-release",
                    "l2",
                    ["cargo", "build", "--release", "--locked", "-p", "norma-cli", "-p", "norma-eval"],
                ),
                CheckSpec(
                    "eval-truth-decay",
                    "l2",
                    [eval_bin, "--truth-decay-bench", "--json"],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "eval-core-gates",
                    "l2",
                    [eval_bin, "--all-gates", "--json"],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "memory-value-unit",
                    "l2",
                    [sys.executable, "-B", "-m", "unittest", "-v", "scripts/test_memory_value.py"],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "memory-value-verify",
                    "l2",
                    [
                        sys.executable,
                        "-B",
                        "scripts/verify-memory-value.py",
                        "--bin",
                        norma_bin,
                        "--json",
                    ],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "mcp-tool-calling-unit",
                    "l2",
                    [
                        sys.executable,
                        "-B",
                        "-m",
                        "unittest",
                        "-v",
                        "scripts/memory_eval/test_eval_mcp_tool_calling.py",
                    ],
                    needs_norma_bin=True,
                ),
            ]
        )

    if tier_idx >= 3:
        # Keep the G08 worker clear of simultaneous corpus tests. Each gate
        # still uses its own internal concurrency and original thresholds.
        eval_test_cmd = [
            "cargo", "test", "--locked", "--release", "-p", "norma-eval", "--", "--test-threads=1",
        ]
        if not include_perf:
            eval_test_cmd.extend(["--skip", "tests::g11_to_g20_ultra_strict_full_suite_isolated"])
        plan.append(CheckSpec("cargo-test-eval-release", "l3", eval_test_cmd, needs_norma_bin=True))

        if include_perf:
            plan.append(
                CheckSpec(
                    "eval-ultra-strict",
                    "l3",
                    [eval_bin, "--ultra-strict", "--json"],
                    needs_norma_bin=True,
                )
            )
        else:
            plan.append(
                CheckSpec(
                    "eval-gates-g11-g17",
                    "l3",
                    [
                        eval_bin,
                        "--gate",
                        "G11",
                        "--gate",
                        "G12",
                        "--gate",
                        "G13",
                        "--gate",
                        "G14",
                        "--gate",
                        "G15",
                        "--gate",
                        "G16",
                        "--gate",
                        "G17",
                        "--json",
                    ],
                    needs_norma_bin=True,
                )
            )

    return plan


def summarize_output(stdout: str, stderr: str) -> str:
    stripped = stdout.strip()
    if stripped.startswith("{") and stripped.endswith("}"):
        try:
            parsed = json.loads(stripped)
            if isinstance(parsed, dict):
                parts: list[str] = []
                for key in ("ok", "passed", "all_passed", "version", "verdict", "status"):
                    if key in parsed:
                        parts.append(f"{key}={parsed[key]}")
                if "errors" in parsed and isinstance(parsed["errors"], list):
                    parts.append(f"errors={len(parsed['errors'])}")
                if parts:
                    return ", ".join(parts)
        except json.JSONDecodeError:
            pass
    lines = [ln.strip() for ln in (stdout + "\n" + stderr).splitlines() if ln.strip()]
    if not lines:
        return ""
    for ln in reversed(lines):
        if len(ln) <= 180:
            return ln
    return lines[-1][:180]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Run Norma's layered verification gates (l0, l1, l2, l3)."
    )
    parser.add_argument(
        "--tier",
        choices=TIERS,
        default="l0",
        help="Verification tier to run: l0 (static), l1 (+clippy/prod tests), l2 (+release/core gates/memory value), l3 (+G11-G17/eval release tests).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print a single JSON report to stdout.",
    )
    parser.add_argument(
        "--include-perf",
        action="store_true",
        help="In l3, include the hardware-sensitive full --ultra-strict suite and full norma-eval release tests.",
    )
    parser.add_argument(
        "--jobs",
        type=int,
        default=int(os.environ.get("CARGO_BUILD_JOBS", "4")),
        help="CARGO_BUILD_JOBS value for Cargo invocations (default: env or 4).",
    )
    parser.add_argument(
        "--keep-going",
        action="store_true",
        help="Continue running subsequent checks after a failure.",
    )
    args = parser.parse_args(argv)

    plan = build_plan(args.tier, REPO_ROOT, args.include_perf)
    env_base = os.environ.copy()
    cargo_bin = Path.home() / ".cargo" / "bin"
    if cargo_bin.is_dir():
        cur_path = env_base.get("PATH", "")
        if str(cargo_bin) not in cur_path.split(os.pathsep):
            env_base["PATH"] = f"{cargo_bin}{os.pathsep}{cur_path}" if cur_path else str(cargo_bin)
    env_base["CARGO_BUILD_JOBS"] = str(args.jobs)
    norma_bin = str(REPO_ROOT / "target" / "release" / "norma")

    t0 = time.monotonic()
    results: list[dict[str, object]] = []
    overall_ok = True

    for spec in plan:
        env = env_base.copy()
        if spec.needs_norma_bin:
            env["NORMA_BIN"] = norma_bin

        step_start = time.monotonic()
        if spec.fn is not None:
            fn_ok, detail = spec.fn(REPO_ROOT)
            rc = 0 if fn_ok else 1
            stdout, stderr = (detail, "") if fn_ok else ("", detail)
        else:
            try:
                proc = subprocess.run(
                    spec.cmd,
                    cwd=REPO_ROOT,
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                rc = proc.returncode
                stdout, stderr = proc.stdout, proc.stderr
            except FileNotFoundError as exc:
                rc = 127
                stdout, stderr = "", f"command not found: {exc.filename or spec.cmd[0]}"
        duration_ms = int((time.monotonic() - step_start) * 1000)
        ok = rc == 0
        summary = summarize_output(stdout, stderr)
        ratchet_error: str | None = None
        warnings_count: int | None = None
        if spec.max_warnings is not None and ok:
            m = RUST_L1_SUMMARY_RE.search(stdout + "\n" + stderr)
            if m is None:
                ok = False
                ratchet_error = "could not parse warning count from Rust L1 Security Gate Summary"
            else:
                warnings_count = int(m.group(2))
                if warnings_count > spec.max_warnings:
                    ok = False
                    ratchet_error = (
                        f"warnings={warnings_count} exceeds max_warnings ratchet "
                        f"({spec.max_warnings})"
                    )
        if ratchet_error is not None:
            summary = f"{summary} [RATCHET FAIL: {ratchet_error}]" if summary else ratchet_error
        entry: dict[str, object] = {
            "name": spec.name,
            "tier": spec.tier,
            "ok": ok,
            "exit_code": rc,
            "duration_ms": duration_ms,
            "summary": summary,
        }
        if spec.max_warnings is not None:
            entry["max_warnings"] = spec.max_warnings
            if warnings_count is not None:
                entry["warnings"] = warnings_count
        if not ok:
            overall_ok = False
            # Cargo reports failing assertions on stdout and progress on
            # stderr. Keep both tails so a long test list cannot hide a failure.
            tail_lines = stdout.splitlines()[-20:] + stderr.splitlines()[-20:]
            if ratchet_error is not None:
                tail_lines.append(f"[RATCHET FAIL] {ratchet_error}")
            entry["error_tail"] = "\n".join(tail_lines)
            if env_base.get("GITHUB_ACTIONS") == "true":
                # Surface failed checks on the PR without copying user input
                # or arbitrary subprocess output into workflow commands.
                failed = re.findall(r"^test ([\w:]+) \.\.\. FAILED$", stdout, re.MULTILINE)
                detail = f" ({', '.join(failed[:5])})" if failed else ""
                print(f"::error::{spec.name} failed{detail}", file=sys.stderr)
        results.append(entry)

        if not args.json:
            tag = "PASS" if ok else "FAIL"
            print(f"[{tag}] {spec.name} ({duration_ms} ms): {summary}")
            if not ok and entry.get("error_tail"):
                print(entry["error_tail"], file=sys.stderr)

        if not ok and not args.keep_going:
            break

    total_ms = int((time.monotonic() - t0) * 1000)
    report = {
        "tier": args.tier,
        "include_perf": args.include_perf,
        "uring_disabled_by_env": env_base.get("NORMA_DISABLE_URING") == "1",
        "ok": overall_ok,
        "passed": sum(1 for r in results if r["ok"]),
        "failed": sum(1 for r in results if not r["ok"]),
        "total": len(results),
        "planned": len(plan),
        "duration_ms": total_ms,
        "checks": results,
    }

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        verdict = "PASS" if overall_ok else "FAIL"
        print(
            f"=== verify-norma --tier {args.tier} ({verdict}): "
            f"{report['passed']}/{report['planned']} passed in {total_ms} ms ==="
        )
    if env_base.get("GITHUB_ACTIONS") == "true":
        print(
            f"::notice::Norma {args.tier} passed {report['passed']}/{report['planned']}, "
            f"uring_disabled_by_env={report['uring_disabled_by_env']}, include_perf={args.include_perf}",
            file=sys.stderr,
        )
    return 0 if overall_ok else 1


if __name__ == "__main__":
    sys.exit(main())
