#!/usr/bin/env python3
"""Unified tiered verification CLI for Norma v2 (Blood) (l0 | l1 | l2 | l3)."""

from __future__ import annotations

import argparse
from collections.abc import Callable
from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

REPO_ROOT = Path(__file__).resolve().parent.parent
TIERS = ("l0", "l1", "l2", "l3")
BLOOD_LINT_MAX_WARNINGS = 0
BLOOD_LINT_FINDINGS_RE = re.compile(r"ok:\s*(\d+)\s+lint\s+findings?")
SCHEMA_TOOL_CONST_RE = re.compile(
    r'pub\s+const\s+TOOL_MEM_[A-Z0-9_]+\s*:\s*str\s*=\s*"(mem_[a-z0-9_]+)"'
)
DOC_MEM_IDENT_RE = re.compile(r"\bmem_[A-Za-z0-9_]+\b")


@dataclass(frozen=True)
class CheckSpec:
    name: str
    tier: str
    cmd: list[str] = field(default_factory=list)
    fn: Callable[[Path], tuple[bool, str]] | None = None
    needs_norma_bin: bool = False
    check_zero_lint: bool = False


def resolve_blood_bin() -> str:
    env_bin = os.environ.get("NORMA_BLOOD_BIN")
    if env_bin:
        return env_bin
    found = shutil.which("blood")
    if found:
        return found
    home_bin = Path.home() / ".blood" / "bin" / "blood"
    if home_bin.is_file():
        return str(home_bin)
    return "blood"


def check_mcp_docs_subset(repo_root: Path) -> tuple[bool, str]:
    schemas_path = repo_root / "packages" / "norma_mcp" / "v2_server.blood"
    mcp_doc_path = repo_root / "docs" / "mcp.md"
    codex_tools_path = repo_root / "scripts" / "codex-tools.py"
    if not schemas_path.is_file():
        return False, f"missing schema SSOT: {schemas_path.relative_to(repo_root)}"
    if not mcp_doc_path.is_file():
        return False, f"missing MCP doc: {mcp_doc_path.relative_to(repo_root)}"
    if not codex_tools_path.is_file():
        return False, f"missing codex helper: {codex_tools_path.relative_to(repo_root)}"
    exported = set(SCHEMA_TOOL_CONST_RE.findall(schemas_path.read_text(encoding="utf-8")))
    if not exported:
        return False, "no exported TOOL_MEM_* constants found in packages/norma_mcp/v2_server.blood"
    documented = set(DOC_MEM_IDENT_RE.findall(mcp_doc_path.read_text(encoding="utf-8")))
    unknown_doc = sorted(documented - exported)
    if unknown_doc:
        return (
            False,
            f"unknown MCP tool(s) in docs/mcp.md not exported by v2_server.blood: {', '.join(unknown_doc)}",
        )
    missing = sorted(exported - documented)
    if missing:
        return False, f"missing exported MCP tool(s) in docs/mcp.md: {', '.join(missing)}"
    codex_tools = set(DOC_MEM_IDENT_RE.findall(codex_tools_path.read_text(encoding="utf-8")))
    unknown_codex = sorted(codex_tools - exported)
    if unknown_codex:
        return (
            False,
            f"unknown MCP tool(s) in scripts/codex-tools.py not exported by v2_server.blood: {', '.join(unknown_codex)}",
        )
    missing_codex = sorted(exported - codex_tools)
    if missing_codex:
        return False, f"missing exported MCP tool(s) in scripts/codex-tools.py: {', '.join(missing_codex)}"
    return (
        True,
        f"ok=True, documented={len(documented)}, codex={len(codex_tools)}, exported={len(exported)}",
    )


def build_plan(
    tier: str,
    repo_root: Path,
    blood_bin: str,
    blood_db: str,
    include_perf: bool,
    include_offline_sync: bool = False,
) -> list[CheckSpec]:
    tier_idx = TIERS.index(tier)
    norma_bin = str(repo_root / "target" / "release" / "norma")
    eval_bin = str(repo_root / "target" / "release" / "norma-eval")
    blood_cmd = [blood_bin, "--db", blood_db]

    plan: list[CheckSpec] = [
        CheckSpec("arch-check", "l0", ["bash", "scripts/arch-check.sh"]),
        CheckSpec("blood-check", "l0", [*blood_cmd, "check", "--frozen"]),
        CheckSpec("blood-lint", "l0", [*blood_cmd, "lint"], check_zero_lint=True),
        CheckSpec(
            "python-hygiene-self-test",
            "l0",
            [sys.executable, "-B", "scripts/check-python-hygiene.py", "--self-test"],
        ),
        CheckSpec(
            "python-hygiene",
            "l0",
            [sys.executable, "-B", "scripts/check-python-hygiene.py", "--json"],
        ),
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
                    "blood-test-prod",
                    "l1",
                    [
                        *blood_cmd, "test",
                        "packages/norma_core",
                        "packages/norma_store",
                        "packages/norma_mcp",
                        "packages/norma_cli",
                    ],
                ),
                CheckSpec(
                    "blood-test-prop",
                    "l1",
                    [
                        *blood_cmd, "test",
                        "packages/norma_core",
                        "packages/norma_eval",
                        "--seeds", "0:8",
                    ],
                ),
            ]
        )

    if tier_idx >= 2:
        (repo_root / "target" / "release").mkdir(parents=True, exist_ok=True)
        plan.extend(
            [
                CheckSpec(
                    "blood-build-norma",
                    "l2",
                    [*blood_cmd, "build", "--frozen", "--release", "norma_cli.main", "-o", norma_bin],
                ),
                CheckSpec(
                    "blood-build-eval",
                    "l2",
                    [*blood_cmd, "build", "--frozen", "--release", "norma_eval.main", "-o", eval_bin],
                ),
                CheckSpec(
                    "client-consistency",
                    "l2",
                    [sys.executable, "-B", "-m", "unittest", "-v", "scripts/test_client_consistency.py",
                     "scripts/test_memory_policy.py"],
                    needs_norma_bin=True,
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
                        sys.executable, "-B", "scripts/verify-memory-value.py",
                        "--bin", norma_bin, "--json",
                    ],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "session-retrieval",
                    "l2",
                    [sys.executable, "-B", "-m", "unittest", "-v", "scripts/memory_eval/test_retrieval.py"],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "state-reopen",
                    "l2",
                    [sys.executable, "-B", "scripts/memory_eval/state.py", norma_bin,
                     "--check", "--evaluator", eval_bin],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "decision-projection",
                    "l2",
                    [sys.executable, "-B", "scripts/memory_eval/decision_bench.py", "--candidate", norma_bin,
                     "--check"],
                    needs_norma_bin=True,
                ),
                *[
                    CheckSpec(
                        f"eval-decision-replay-{name}", "l2",
                        [sys.executable, "-B", "scripts/memory_eval/decision_recording.py",
                         f"scripts/fixtures/decisions/{name}.json", "--evaluator", eval_bin],
                    )
                    for name in ("qwen15", "qwen7")
                ],
                CheckSpec(
                    "domain-recall",
                    "l2",
                    [
                        sys.executable, "-B", "-m", "scripts.memory_eval.domain_recall",
                        "--bin", norma_bin, "--check", "--bm25", "--json",
                    ],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "mcp-tool-calling-unit",
                    "l2",
                    [
                        sys.executable, "-B", "-m", "unittest", "-v",
                        "scripts/memory_eval/test_eval_mcp_tool_calling.py",
                    ],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "amb-adapter-unit",
                    "l2",
                    [
                        sys.executable, "-B", "-m", "unittest", "discover",
                        "-s", "packaging/amb-adapter", "-p", "test_*.py", "-v",
                    ],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "memory-eval-scripts-unit",
                    "l2",
                    [
                        sys.executable, "-B", "-m", "unittest", "-v",
                        "scripts/memory_eval/test_v2_eval_scripts.py",
                        "scripts/memory_eval/test_decision_bench.py",
                    ],
                    needs_norma_bin=True,
                ),
            ]
        )
        if include_offline_sync:
            plan.append(
                CheckSpec(
                    "offline-sync",
                    "l2",
                    ["bash", "scripts/test-offline-sync.sh"],
                    needs_norma_bin=True,
                )
            )

    if tier_idx >= 3:
        g11_g25_flags: list[str] = []
        for gid in range(11, 26):
            g11_g25_flags.extend(["--gate", f"G{gid:02d}"])
        plan.extend(
            [
                CheckSpec(
                    "blood-test-release-seeds",
                    "l3",
                    [*blood_cmd, "test", "--release", "--seeds", "0:32"],
                ),
                CheckSpec(
                    "blood-test-release-eval",
                    "l3",
                    [*blood_cmd, "test", "--release", "packages/norma_eval"],
                ),
                CheckSpec(
                    "eval-gates-g11-g25",
                    "l3",
                    [eval_bin, *g11_g25_flags, "--json"],
                    needs_norma_bin=True,
                ),
                CheckSpec(
                    "eval-crash-sweep",
                    "l3",
                    [eval_bin, "--crash-sweep", "--json"],
                    needs_norma_bin=True,
                ),
            ]
        )
        if include_perf:
            plan.append(
                CheckSpec(
                    "eval-ultra-strict",
                    "l3",
                    [eval_bin, "--ultra-strict", "--json"],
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
                for key in (
                    "ok",
                    "passed",
                    "all_passed",
                    "version",
                    "passed_count",
                    "total_count",
                    "files_scanned",
                    "sim_edges",
                    "sim_checks",
                    "rows",
                    "changed",
                    "unsafe_values",
                ):
                    if key in parsed:
                        parts.append(f"{key}={parsed[key]}")
                if "errors" in parsed and isinstance(parsed["errors"], list):
                    parts.append(f"errors={len(parsed['errors'])}")
                if "violations" in parsed and isinstance(parsed["violations"], list):
                    parts.append(f"violations={len(parsed['violations'])}")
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
        description="Run Norma v2 (Blood) layered verification gates (l0, l1, l2, l3)."
    )
    parser.add_argument(
        "--tier",
        choices=TIERS,
        default="l0",
        help="Verification tier: l0 (static/lint/hygiene/parity), l1 (+unit/prop tests), l2 (+release/truth-decay/G01-G10/memory-value/MCP/AMB), l3 (+release seeds 0:32/G11-G25/SimFs crash-sweep).",
    )
    parser.add_argument("--json", action="store_true", help="Print a single JSON report to stdout.")
    parser.add_argument("--include-perf", action="store_true", help="In l3, also run full --ultra-strict (G01-G25) pass.")
    parser.add_argument("--include-offline-sync", action="store_true", help="In l2/l3, also run scripts/test-offline-sync.sh.")
    parser.add_argument("--blood-db", default=os.environ.get("NORMA_BLOOD_DB", "/tmp/blood-db-verify-norma"), help="Blood compiler DB path.")
    parser.add_argument("--keep-going", action="store_true", help="Continue running subsequent checks after a failure.")
    args = parser.parse_args(argv)

    blood_bin = resolve_blood_bin()
    plan = build_plan(
        args.tier,
        REPO_ROOT,
        blood_bin,
        args.blood_db,
        args.include_perf,
        args.include_offline_sync,
    )
    env_base = os.environ.copy()
    blood_dir = str(Path(blood_bin).resolve().parent) if Path(blood_bin).is_file() else str(Path.home() / ".blood" / "bin")
    cur_path = env_base.get("PATH", "")
    if blood_dir not in cur_path.split(os.pathsep):
        env_base["PATH"] = f"{blood_dir}{os.pathsep}{cur_path}" if cur_path else blood_dir
    norma_bin = str(REPO_ROOT / "target" / "release" / "norma")

    t0 = time.monotonic()
    results: list[dict[str, object]] = []
    overall_ok = True
    failed_builds: set[str] = set()

    for spec in plan:
        env = env_base.copy()
        if spec.needs_norma_bin:
            env["NORMA_BIN"] = norma_bin

        step_start = time.monotonic()
        # With --keep-going, a failed compiler may leave last run's executable
        # in target/. Never use those bytes as evidence about this revision.
        blocked = (
            (spec.needs_norma_bin and "blood-build-norma" in failed_builds)
            or ((spec.name.startswith("eval-") or spec.name == "state-reopen") and "blood-build-eval" in failed_builds)
        )
        if blocked:
            rc = None
            stdout, stderr = "", "blocked by a failed release build"
        elif spec.fn is not None:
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
        lint_error: str | None = None
        if spec.check_zero_lint and ok:
            m = BLOOD_LINT_FINDINGS_RE.search(stdout + "\n" + stderr)
            if m is None:
                ok = False
                lint_error = "could not verify zero lint findings from blood lint output"
            elif int(m.group(1)) > BLOOD_LINT_MAX_WARNINGS:
                ok = False
                lint_error = f"blood lint reported {m.group(1)} findings (limit {BLOOD_LINT_MAX_WARNINGS})"
        if lint_error is not None:
            summary = f"{summary} [LINT FAIL: {lint_error}]" if summary else lint_error

        entry: dict[str, object] = {
            "name": spec.name,
            "tier": spec.tier,
            "ok": ok,
            "exit_code": rc,
            "duration_ms": duration_ms,
            "summary": summary,
        }
        if not ok:
            overall_ok = False
            if spec.name.startswith("blood-build-"):
                failed_builds.add(spec.name)
            if blocked:
                entry["blocked"] = True
            tail_lines = stdout.splitlines()[-20:] + stderr.splitlines()[-20:]
            if lint_error is not None:
                tail_lines.append(f"[LINT FAIL] {lint_error}")
            entry["error_tail"] = "\n".join(tail_lines)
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
        "include_offline_sync": args.include_offline_sync,
        "toolchain": "blood",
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
        print(f"=== verify-norma --tier {args.tier} ({verdict}): {report['passed']}/{report['planned']} passed in {total_ms} ms ===")
    return 0 if overall_ok else 1


if __name__ == "__main__":
    sys.exit(main())
