#!/usr/bin/env python3
"""Deadlock-proof stdio JSON-RPC subprocess wrapper for Norma MCP."""

from __future__ import annotations

import json
from pathlib import Path
import queue
import shutil
import subprocess
import tempfile
import threading
import time
from typing import Any, Sequence


class NormaProcessError(RuntimeError):
    """Raised when the Norma MCP subprocess fails or times out."""


class NormaMcpProcess:
    """Deadlock-proof stdio JSON-RPC client for a Norma MCP subprocess.

    Redirects child stderr directly to `<work_dir>/serve.stderr.log` on disk
    instead of an OS pipe so arbitrary stderr volume (>= 64 KiB) can never
    block the child process. Removes `serve.stderr.log` automatically on close.
    """

    def __init__(
        self,
        command: Sequence[str],
        *,
        work_dir: Path | None = None,
        env: dict[str, str] | None = None,
        timeout_s: float = 30.0,
    ) -> None:
        self._command = list(command)
        self._owns_work_dir = work_dir is None
        self._work_dir = (
            Path(tempfile.mkdtemp(prefix="norma-amb-"))
            if work_dir is None
            else Path(work_dir)
        )
        self._work_dir.mkdir(parents=True, exist_ok=True)
        self.stderr_log_path = self._work_dir / "serve.stderr.log"
        self._env = env
        self._timeout_s = timeout_s

        self._proc: subprocess.Popen[str] | None = None
        self._stderr_file: Any = None
        self._lines: queue.Queue[str | None] = queue.Queue()
        self._reader_thread: threading.Thread | None = None
        self._next_id = 0
        self._closed = False
        self.returncode: int | None = None

    def start(self) -> NormaMcpProcess:
        if self._proc is not None:
            return self
        self._stderr_file = open(self.stderr_log_path, "wb")
        try:
            self._proc = subprocess.Popen(
                self._command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=self._stderr_file,
                env=self._env,
                text=True,
                encoding="utf-8",
                bufsize=1,
            )
        except Exception:
            self._close_stderr_file()
            self._cleanup_stderr_log()
            if self._owns_work_dir:
                shutil.rmtree(self._work_dir, ignore_errors=True)
            raise
        self._reader_thread = threading.Thread(
            target=self._read_stdout, name="norma-mcp-stdout", daemon=True
        )
        self._reader_thread.start()
        return self

    def _read_stdout(self) -> None:
        assert self._proc is not None and self._proc.stdout is not None
        try:
            for line in self._proc.stdout:
                self._lines.put(line)
        except Exception:
            pass
        finally:
            self._lines.put(None)

    def rpc(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        if self._proc is None:
            self.start()
        assert self._proc is not None and self._proc.stdin is not None
        self._next_id += 1
        req_id = self._next_id
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
        if params is not None:
            payload["params"] = params
        wire = json.dumps(payload, ensure_ascii=False, separators=(",", ":")) + "\n"
        try:
            self._proc.stdin.write(wire)
            self._proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError) as exc:
            raise NormaProcessError(f"mcp write failed for {method}: {exc}") from exc

        deadline = time.monotonic() + self._timeout_s
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise NormaProcessError(f"mcp timeout waiting for {method} (id={req_id})")
            try:
                line = self._lines.get(timeout=remaining)
            except queue.Empty as exc:
                raise NormaProcessError(
                    f"mcp timeout waiting for {method} (id={req_id})"
                ) from exc
            if line is None:
                raise NormaProcessError(f"mcp eof waiting for {method} (id={req_id})")
            line = line.strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError as exc:
                raise NormaProcessError(f"mcp invalid json line: {exc}") from exc
            if not isinstance(msg, dict):
                raise NormaProcessError("mcp response must be a JSON object")
            if msg.get("id") == req_id:
                if "error" in msg and msg["error"] is not None:
                    raise NormaProcessError(f"mcp rpc error for {method}: {msg['error']}")
                return msg

    def initialize(self) -> dict[str, Any]:
        return self.rpc(
            "initialize",
            {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "norma-amb-adapter", "version": "1.0.0"},
            },
        )

    def call_tool(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        resp = self.rpc("tools/call", {"name": name, "arguments": arguments})
        result = resp.get("result")
        if not isinstance(result, dict):
            raise NormaProcessError(f"mcp tool {name} returned non-object result")
        if result.get("isError"):
            raise NormaProcessError(f"mcp tool {name} returned isError: {result}")
        content = result.get("content")
        if isinstance(content, list) and content:
            first = content[0]
            if isinstance(first, dict) and isinstance(first.get("text"), str):
                text = first["text"]
                try:
                    parsed = json.loads(text)
                    if isinstance(parsed, dict):
                        return parsed
                except json.JSONDecodeError:
                    return {"text": text}
        return result

    def _close_stderr_file(self) -> None:
        if self._stderr_file is not None:
            try:
                self._stderr_file.flush()
            except OSError:
                pass
            try:
                self._stderr_file.close()
            except OSError:
                pass
            self._stderr_file = None

    def _cleanup_stderr_log(self) -> None:
        try:
            if self.stderr_log_path.exists():
                self.stderr_log_path.unlink()
        except OSError:
            pass

    def close(self) -> int | None:
        if self._closed:
            return self.returncode
        self._closed = True
        proc = self._proc
        self._proc = None
        if proc is not None:
            if proc.stdin is not None:
                try:
                    proc.stdin.close()
                except OSError:
                    pass
            try:
                proc.wait(timeout=min(5.0, self._timeout_s))
            except subprocess.TimeoutExpired:
                proc.terminate()
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=2.0)
            self.returncode = proc.returncode
            if proc.stdout is not None:
                try:
                    proc.stdout.close()
                except OSError:
                    pass
        if self._reader_thread is not None:
            self._reader_thread.join(timeout=1.0)
            self._reader_thread = None
        self._close_stderr_file()
        self._cleanup_stderr_log()
        if self._owns_work_dir:
            shutil.rmtree(self._work_dir, ignore_errors=True)
        return self.returncode

    def __enter__(self) -> NormaMcpProcess:
        self.start()
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
