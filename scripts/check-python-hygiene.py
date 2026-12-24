#!/usr/bin/env python3
"""Static Python hygiene gate for scripts/ and packaging/.

Forbids passing undrained `stderr=subprocess.PIPE` to `subprocess.Popen`
(which can deadlock once child stderr fills the 64 KiB OS pipe buffer) unless
explicitly annotated with `# STDERR-DRAINED:`.
"""

from __future__ import annotations

import argparse
import ast
from dataclasses import dataclass
import json
from pathlib import Path
import sys
import textwrap

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_SCAN_DIRS = ("scripts", "packaging")
ALLOW_MARKER = "# STDERR-DRAINED:"


@dataclass(frozen=True)
class Violation:
    path: str
    line: int
    message: str

    def to_dict(self) -> dict[str, object]:
        return {"path": self.path, "line": self.line, "message": self.message}


class _PopenStderrChecker(ast.NodeVisitor):
    def __init__(self, source: str, display_path: str) -> None:
        self._lines = source.splitlines()
        self._display_path = display_path
        self._subprocess_aliases: set[str] = set()
        self._popen_names: set[str] = set()
        self._pipe_names: set[str] = set()
        self.violations: list[Violation] = []

    def visit_Import(self, node: ast.Import) -> None:
        for alias in node.names:
            if alias.name == "subprocess":
                self._subprocess_aliases.add(alias.asname or alias.name)
        self.generic_visit(node)

    def visit_ImportFrom(self, node: ast.ImportFrom) -> None:
        if node.module == "subprocess" and node.level == 0:
            for alias in node.names:
                local = alias.asname or alias.name
                if alias.name == "Popen":
                    self._popen_names.add(local)
                elif alias.name == "PIPE":
                    self._pipe_names.add(local)
        self.generic_visit(node)

    def _is_popen_call(self, func: ast.expr) -> bool:
        if isinstance(func, ast.Name) and func.id in self._popen_names:
            return True
        if (
            isinstance(func, ast.Attribute)
            and func.attr == "Popen"
            and isinstance(func.value, ast.Name)
            and func.value.id in self._subprocess_aliases
        ):
            return True
        return False

    def _is_pipe_expr(self, expr: ast.expr) -> bool:
        if isinstance(expr, ast.Name) and expr.id in self._pipe_names:
            return True
        if (
            isinstance(expr, ast.Attribute)
            and expr.attr == "PIPE"
            and isinstance(expr.value, ast.Name)
            and expr.value.id in self._subprocess_aliases
        ):
            return True
        return False

    def _has_drained_annotation(self, node: ast.Call) -> bool:
        start = max(1, node.lineno - 1)
        end = getattr(node, "end_lineno", node.lineno) or node.lineno
        for lineno in range(start, min(end, len(self._lines)) + 1):
            line = self._lines[lineno - 1]
            if lineno == node.lineno - 1 and not line.lstrip().startswith("#"):
                continue
            if ALLOW_MARKER in line:
                return True
        return False

    def visit_Call(self, node: ast.Call) -> None:
        if self._is_popen_call(node.func):
            stderr_nodes: list[ast.expr] = []
            for kw in node.keywords:
                if kw.arg == "stderr" and self._is_pipe_expr(kw.value):
                    stderr_nodes.append(kw.value)
            # Popen(args, bufsize=-1, executable=None, stdin=None, stdout=None, stderr=None, ...)
            if len(node.args) >= 6 and self._is_pipe_expr(node.args[5]):
                stderr_nodes.append(node.args[5])
            if stderr_nodes and not self._has_drained_annotation(node):
                for expr in stderr_nodes:
                    self.violations.append(
                        Violation(
                            path=self._display_path,
                            line=expr.lineno,
                            message=(
                                "subprocess.Popen(..., stderr=subprocess.PIPE) risks a "
                                "64 KiB pipe deadlock; redirect stderr to a file/DEVNULL "
                                "or annotate with `# STDERR-DRAINED: <reason>`"
                            ),
                        )
                    )
        self.generic_visit(node)


def scan_source(source: str, display_path: str) -> list[Violation]:
    tree = ast.parse(source, filename=display_path)
    checker = _PopenStderrChecker(source, display_path)
    checker.visit(tree)
    return checker.violations


def scan_paths(repo_root: Path, scan_dirs: tuple[str, ...] = DEFAULT_SCAN_DIRS) -> tuple[int, list[Violation]]:
    files_scanned = 0
    violations: list[Violation] = []
    for rel_dir in scan_dirs:
        base = repo_root / rel_dir
        if not base.is_dir():
            continue
        for py_file in sorted(base.rglob("*.py")):
            if "__pycache__" in py_file.parts:
                continue
            files_scanned += 1
            rel_path = py_file.relative_to(repo_root).as_posix()
            source = py_file.read_text(encoding="utf-8")
            violations.extend(scan_source(source, rel_path))
    return files_scanned, violations


def run_self_test() -> int:
    cases: list[tuple[str, str, int]] = [
        (
            "direct_popen_stderr_pipe_flagged",
            textwrap.dedent(
                """\
                import subprocess
                subprocess.Popen(["norma", "mcp"], stderr=subprocess.PIPE)
                """
            ),
            1,
        ),
        (
            "from_import_popen_pipe_flagged",
            textwrap.dedent(
                """\
                from subprocess import Popen, PIPE
                Popen(["norma", "mcp"], stderr=PIPE)
                """
            ),
            1,
        ),
        (
            "aliased_subprocess_flagged",
            textwrap.dedent(
                """\
                import subprocess as sp
                sp.Popen(["norma", "mcp"], stdout=sp.PIPE, stderr=sp.PIPE)
                """
            ),
            1,
        ),
        (
            "annotated_inline_allowed",
            textwrap.dedent(
                """\
                import subprocess
                subprocess.Popen(
                    ["norma", "mcp"],
                    stderr=subprocess.PIPE,  # STDERR-DRAINED: dedicated reader thread
                )
                """
            ),
            0,
        ),
        (
            "annotated_preceding_comment_allowed",
            textwrap.dedent(
                """\
                import subprocess
                # STDERR-DRAINED: drained via communicate() immediately
                subprocess.Popen(["norma", "mcp"], stderr=subprocess.PIPE)
                """
            ),
            0,
        ),
        (
            "stderr_file_or_devnull_allowed",
            textwrap.dedent(
                """\
                import subprocess
                fh = open("serve.stderr.log", "wb")
                subprocess.Popen(["norma", "mcp"], stderr=fh)
                subprocess.Popen(["norma", "mcp"], stderr=subprocess.DEVNULL)
                """
            ),
            0,
        ),
        (
            "positional_stderr_pipe_flagged",
            textwrap.dedent(
                """\
                import subprocess
                subprocess.Popen(["norma", "mcp"], -1, None, None, None, subprocess.PIPE)
                """
            ),
            1,
        ),
        (
            "positional_stderr_pipe_annotated_allowed",
            textwrap.dedent(
                """\
                import subprocess
                subprocess.Popen(
                    ["norma", "mcp"], -1, None, None, None, subprocess.PIPE
                )  # STDERR-DRAINED: reader thread drains stderr
                """
            ),
            0,
        ),
        (
            "subprocess_run_stderr_pipe_allowed",
            textwrap.dedent(
                """\
                import subprocess
                subprocess.run(["norma", "--version"], stderr=subprocess.PIPE)
                """
            ),
            0,
        ),
    ]

    for name, src, expected in cases:
        found = scan_source(src, f"<self-test:{name}>")
        if len(found) != expected:
            print(
                f"FAIL self-test {name}: expected {expected} violations, got {len(found)}: {found}",
                file=sys.stderr,
            )
            return 1
    print(f"check-python-hygiene self-test: OK ({len(cases)}/{len(cases)} cases passed)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="AST hygiene check banning undrained subprocess.Popen(..., stderr=subprocess.PIPE)."
    )
    parser.add_argument(
        "--repo",
        type=Path,
        default=REPO_ROOT,
        help="Repository root directory (default: auto-detected).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in AST checker self-tests and exit.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit JSON report.",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    files_scanned, violations = scan_paths(args.repo.resolve())
    if args.json:
        print(
            json.dumps(
                {
                    "ok": len(violations) == 0,
                    "files_scanned": files_scanned,
                    "violations": [v.to_dict() for v in violations],
                },
                indent=2,
            )
        )
    else:
        for v in violations:
            print(f"{v.path}:{v.line}: {v.message}", file=sys.stderr)
        if not violations:
            print(
                f"check-python-hygiene: OK (scanned {files_scanned} files, 0 violations)"
            )
    return 0 if not violations else 1


if __name__ == "__main__":
    sys.exit(main())
