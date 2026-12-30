#!/usr/bin/env python3
"""Deadlock-proof stdio JSON-RPC 2.0 subprocess wrapper for Norma v2 MCP."""

from __future__ import annotations

import json
import os
from pathlib import Path
import queue
import shutil
import subprocess
import tempfile
import threading
import time
from typing import Any, Sequence

MAX_JSONRPC_BATCH_ITEMS = 32
MAX_JSONRPC_BATCH_BYTES = 220 * 1024


class NormaProcessError(RuntimeError):
    """Raised when the Norma MCP subprocess fails or times out."""


def _unwrap_tool_result(name: str, resp: dict[str, Any]) -> dict[str, Any]:
    if "error" in resp and resp["error"] is not None:
        raise NormaProcessError(f"mcp rpc error for {name}: {resp['error']}")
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


class NormaMcpProcess:
    """Deadlock-proof stdio JSON-RPC client for a Norma v2 MCP subprocess.

    Redirects child stderr directly to `<work_dir>/serve.stderr.log` on disk
    instead of an OS pipe so arbitrary stderr volume (>= 64 KiB) can never
    block the child process. Removes `serve.stderr.log` automatically on close.
    Supports both single requests and <= 32-item JSON-RPC 2.0 batch lines.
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
        self._work_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            self._work_dir.chmod(0o700)
        except OSError:
            pass
        self.stderr_log_path = self._work_dir / "serve.stderr.log"
        self._env = env
        self._timeout_s = timeout_s

        self._proc: subprocess.Popen[str] | None = None
        self._stderr_file: Any = None
        self._lines: queue.Queue[str | None] = queue.Queue()
        self._reader_thread: threading.Thread | None = None
        self._rpc_lock = threading.Lock()
        self._next_id = 0
        self._closed = False
        self.returncode: int | None = None

    def start(self) -> NormaMcpProcess:
        if self._proc is not None:
            return self
        fd = os.open(
            self.stderr_log_path,
            os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0),
            0o600,
        )
        try:
            os.fchmod(fd, 0o600)
        except Exception:
            os.close(fd)
            raise
        self._stderr_file = os.fdopen(fd, "wb")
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

    def _await_json_message(self, label: str, deadline: float) -> Any:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise NormaProcessError(f"mcp timeout waiting for {label}")
            try:
                line = self._lines.get(timeout=remaining)
            except queue.Empty as exc:
                raise NormaProcessError(f"mcp timeout waiting for {label}") from exc
            if line is None:
                raise NormaProcessError(f"mcp eof waiting for {label}")
            line = line.strip()
            if not line:
                continue
            try:
                return json.loads(line)
            except json.JSONDecodeError as exc:
                raise NormaProcessError(f"mcp invalid json line: {exc}") from exc

    def is_alive(self) -> bool:
        return (
            self._proc is not None
            and not self._closed
            and self._proc.poll() is None
        )

    def rpc(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        with self._rpc_lock:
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
                msg = self._await_json_message(f"{method} (id={req_id})", deadline)
                if not isinstance(msg, dict):
                    raise NormaProcessError("mcp response must be a JSON object")
                rid = msg.get("id")
                if rid is None and msg.get("error") is not None:
                    raise NormaProcessError(
                        f"mcp rpc error for {method}: {msg['error']}"
                    )
                if not isinstance(rid, bool) and rid == req_id:
                    if "error" in msg and msg["error"] is not None:
                        raise NormaProcessError(
                            f"mcp rpc error for {method}: {msg['error']}"
                        )
                    return msg

    def rpc_batch(
        self, calls: Sequence[tuple[str, dict[str, Any] | None]]
    ) -> list[dict[str, Any]]:
        if not calls:
            return []
        if len(calls) == 1:
            method, params = calls[0]
            return [self.rpc(method, params)]
        if len(calls) > MAX_JSONRPC_BATCH_ITEMS:
            raise ValueError(
                f"JSON-RPC batch size {len(calls)} exceeds Norma v2 limit {MAX_JSONRPC_BATCH_ITEMS}"
            )
        with self._rpc_lock:
            if self._proc is None:
                self.start()
            assert self._proc is not None and self._proc.stdin is not None
            req_ids: list[int] = []
            batch_payload: list[dict[str, Any]] = []
            for method, params in calls:
                self._next_id += 1
                rid = self._next_id
                req_ids.append(rid)
                entry: dict[str, Any] = {"jsonrpc": "2.0", "id": rid, "method": method}
                if params is not None:
                    entry["params"] = params
                batch_payload.append(entry)
            wire = (
                json.dumps(batch_payload, ensure_ascii=False, separators=(",", ":"))
                + "\n"
            )
            try:
                self._proc.stdin.write(wire)
                self._proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError) as exc:
                raise NormaProcessError(f"mcp batch write failed: {exc}") from exc

            expected = set(req_ids)
            by_id: dict[int, dict[str, Any]] = {}
            deadline = time.monotonic() + self._timeout_s
            while len(by_id) < len(req_ids):
                msg = self._await_json_message(
                    f"batch[{req_ids[0]}..{req_ids[-1]}]", deadline
                )
                items = msg if isinstance(msg, list) else [msg]
                for item in items:
                    if not isinstance(item, dict):
                        raise NormaProcessError(
                            "mcp batch response item must be a JSON object"
                        )
                    rid_val = item.get("id")
                    if rid_val is None and item.get("error") is not None:
                        raise NormaProcessError(
                            f"mcp batch rpc error: {item['error']}"
                        )
                    if (
                        isinstance(rid_val, int)
                        and not isinstance(rid_val, bool)
                        and rid_val in expected
                    ):
                        if "error" in item and item["error"] is not None:
                            raise NormaProcessError(
                                f"mcp batch rpc error (id={rid_val}): {item['error']}"
                            )
                        by_id[rid_val] = item
            return [by_id[rid] for rid in req_ids]

    def initialize(self) -> dict[str, Any]:
        return self.rpc(
            "initialize",
            {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "norma-amb-adapter", "version": "2.0.0"},
            },
        )

    def call_tool(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        resp = self.rpc("tools/call", {"name": name, "arguments": arguments})
        return _unwrap_tool_result(name, resp)

    def call_tools_batch(
        self,
        calls: Sequence[tuple[str, dict[str, Any]]],
        *,
        max_batch_items: int = MAX_JSONRPC_BATCH_ITEMS,
        max_batch_bytes: int = MAX_JSONRPC_BATCH_BYTES,
    ) -> list[dict[str, Any]]:
        if not calls:
            return []
        eff_max_items = max(1, min(max_batch_items, MAX_JSONRPC_BATCH_ITEMS))
        eff_max_bytes = max(8 * 1024, min(max_batch_bytes, MAX_JSONRPC_BATCH_BYTES))
        out: list[dict[str, Any]] = []
        chunk: list[tuple[str, dict[str, Any]]] = []
        chunk_bytes = 2
        for name, arguments in calls:
            est = (
                len(
                    json.dumps(
                        arguments, ensure_ascii=False, separators=(",", ":")
                    ).encode("utf-8")
                )
                + len(name)
                + 96
            )
            if chunk and (
                len(chunk) >= eff_max_items or chunk_bytes + est > eff_max_bytes
            ):
                resps = self.rpc_batch(
                    [("tools/call", {"name": n, "arguments": a}) for n, a in chunk]
                )
                for (n, _), r in zip(chunk, resps):
                    out.append(_unwrap_tool_result(n, r))
                chunk = []
                chunk_bytes = 2
            chunk.append((name, arguments))
            chunk_bytes += est
        if chunk:
            resps = self.rpc_batch(
                [("tools/call", {"name": n, "arguments": a}) for n, a in chunk]
            )
            for (n, _), r in zip(chunk, resps):
                out.append(_unwrap_tool_result(n, r))
        return out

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
