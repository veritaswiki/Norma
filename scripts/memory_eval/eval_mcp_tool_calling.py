#!/usr/bin/env python3
"""Synthetic MCP native tool_calls evaluation harness for Norma.

Supports two modes against a real `norma --data-dir <tmp> mcp` stdio process:
  - replay: deterministic offline OpenAI-format `tool_calls` trajectory covering
            status, 8080->9090 explicit supersede, stale/invalid rejections,
            7070 conflict capture, and post-restart conflict compilation.
  - live:   OpenAI-compatible `/chat/completions` `tool_calls` loop using
            credentials supplied solely via environment variables.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import queue
import re
import subprocess
import sys
import tempfile
import threading
import urllib.error
import urllib.request

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_BIN = REPO_ROOT / "target" / "release" / "norma"
EXPECTED_TOOLS = (
    "mem_compile",
    "mem_deref",
    "mem_assert",
    "mem_blob_put",
    "mem_transition",
    "mem_feedback",
    "mem_status",
)
SPACE_ID = "default"
VERSION_RE = re.compile(r"^norma [0-9]+\.[0-9]+\.[0-9]+$")


class EvalError(Exception):
    def __init__(self, code: str, detail: str = "") -> None:
        super().__init__(detail or code)
        self.code = code
        self.detail = detail


def sanitized_env(root: str) -> dict[str, str]:
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": root,
        "TMPDIR": root,
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "RUST_BACKTRACE": "0",
        "NORMA_LEXICON_PATH": os.path.join(root, "no-external-lexicon"),
        "NO_COLOR": "1",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    for name in ("XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"):
        path = os.path.join(root, name.lower())
        os.makedirs(path, mode=0o700, exist_ok=True)
        env[name] = path
    return env


def validate_binary(path: str, env: dict[str, str], timeout: float) -> str:
    if not os.path.isfile(path):
        raise EvalError("binary_missing")
    if not os.access(path, os.X_OK):
        raise EvalError("binary_not_executable")
    try:
        proc = subprocess.run(
            [path, "--version"],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=timeout,
            encoding="utf-8",
        )
    except subprocess.TimeoutExpired as exc:
        raise EvalError("binary_version_timeout") from exc
    except (OSError, UnicodeError) as exc:
        raise EvalError("binary_version_unrunnable") from exc
    if proc.returncode != 0:
        raise EvalError("binary_version_failed")
    version = proc.stdout.strip()
    if not VERSION_RE.fullmatch(version):
        raise EvalError("binary_version_invalid")
    return version


class McpStdioClient:
    """Minimal line-delimited JSON-RPC 2.0 client over Norma MCP stdio."""

    def __init__(self, binary: str, data_dir: str, env: dict[str, str], timeout: float) -> None:
        self.binary = binary
        self.data_dir = data_dir
        self.env = env
        self.timeout = timeout
        self.proc: subprocess.Popen[str] | None = None
        self.next_id = 0
        self.lines: queue.Queue[str | None] = queue.Queue()

    def __enter__(self) -> McpStdioClient:
        try:
            self.proc = subprocess.Popen(
                [self.binary, "--data-dir", self.data_dir, "mcp"],
                env=self.env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                bufsize=1,
            )
        except OSError as exc:
            raise EvalError("mcp_spawn_failed") from exc
        threading.Thread(target=self._reader, daemon=True).start()
        try:
            self.rpc(
                "initialize",
                {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "norma-tool-eval", "version": "1"},
                },
            )
            self.notify("notifications/initialized", {})
        except Exception:
            self.abort()
            raise
        return self

    def _reader(self) -> None:
        assert self.proc is not None and self.proc.stdout is not None
        try:
            for line in self.proc.stdout:
                self.lines.put(line)
        except Exception:
            pass
        finally:
            self.lines.put(None)

    def notify(self, method: str, params: dict[str, object]) -> None:
        assert self.proc is not None and self.proc.stdin is not None
        msg = {"jsonrpc": "2.0", "method": method, "params": params}
        try:
            self.proc.stdin.write(json.dumps(msg, ensure_ascii=False) + "\n")
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError) as exc:
            raise EvalError("mcp_write_failed") from exc

    def rpc(self, method: str, params: dict[str, object]) -> dict[str, object]:
        assert self.proc is not None and self.proc.stdin is not None
        self.next_id += 1
        req = {"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params}
        try:
            self.proc.stdin.write(json.dumps(req, ensure_ascii=False) + "\n")
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError) as exc:
            raise EvalError("mcp_write_failed") from exc
        try:
            line = self.lines.get(timeout=self.timeout)
        except queue.Empty as exc:
            raise EvalError("mcp_timeout") from exc
        if line is None:
            raise EvalError("mcp_eof")
        try:
            resp = json.loads(line)
        except json.JSONDecodeError as exc:
            raise EvalError("mcp_bad_json") from exc
        if not isinstance(resp, dict) or resp.get("id") != self.next_id:
            raise EvalError("mcp_id_mismatch")
        if "error" in resp or not isinstance(resp.get("result"), dict):
            raise EvalError("mcp_rpc_error")
        return resp["result"]

    def list_tools(self) -> list[dict[str, object]]:
        res = self.rpc("tools/list", {})
        tools = res.get("tools")
        if not isinstance(tools, list):
            raise EvalError("tools_list_invalid")
        return [t for t in tools if isinstance(t, dict)]

    def call_tool(self, name: str, arguments: dict[str, object]) -> tuple[bool, object, str]:
        res = self.rpc("tools/call", {"name": name, "arguments": arguments})
        is_error = bool(res.get("isError"))
        content = res.get("content")
        text = ""
        if isinstance(content, list) and content and isinstance(content[0], dict):
            raw_text = content[0].get("text")
            if isinstance(raw_text, str):
                text = raw_text
        if is_error:
            return False, None, text
        try:
            payload = json.loads(text) if text else {}
        except json.JSONDecodeError as exc:
            raise EvalError("tool_payload_invalid") from exc
        return True, payload, text

    def abort(self) -> None:
        if self.proc is not None and self.proc.poll() is None:
            try:
                self.proc.kill()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=5)
            except Exception:
                pass

    def close(self) -> None:
        if self.proc is None:
            return
        try:
            if self.proc.stdin is not None:
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            rc = self.proc.wait(timeout=self.timeout)
        except subprocess.TimeoutExpired as exc:
            self.abort()
            raise EvalError("mcp_close_timeout") from exc
        if rc != 0:
            raise EvalError("mcp_exit_nonzero")

    def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
        if exc_type is None:
            self.close()
        else:
            self.abort()
        return False


def mcp_tools_to_openai_tools(mcp_tools: list[dict[str, object]]) -> list[dict[str, object]]:
    """Convert MCP tools/list entries into OpenAI-compatible function tool specs."""
    converted: list[dict[str, object]] = []
    for tool in mcp_tools:
        name = tool.get("name")
        desc = tool.get("description", "")
        schema = tool.get("inputSchema", {"type": "object", "properties": {}})
        if not isinstance(name, str) or not isinstance(schema, dict):
            raise EvalError("tool_schema_invalid")
        converted.append(
            {
                "type": "function",
                "function": {
                    "name": name,
                    "description": str(desc),
                    "parameters": schema,
                },
            }
        )
    return converted


def _resolve_ref(value: object, outputs: dict[str, object]) -> object:
    if isinstance(value, dict):
        if set(value.keys()) == {"$from", "path"}:
            step_id = str(value["$from"])
            path = str(value["path"]).split(".")
            cur: object = outputs[step_id]
            for part in path:
                if not isinstance(cur, dict) or part not in cur:
                    raise EvalError("replay_ref_missing", f"{step_id}.{value['path']}")
                cur = cur[part]
            return cur
        return {k: _resolve_ref(v, outputs) for k, v in value.items()}
    if isinstance(value, list):
        return [_resolve_ref(v, outputs) for v in value]
    return value


def build_replay_trajectory() -> list[dict[str, object]]:
    """Return synthetic multi-turn OpenAI-format tool_calls trajectory."""
    return [
        {
            "phase": "before_restart",
            "id": "status_initial",
            "tool_call": {
                "id": "call_01",
                "type": "function",
                "function": {
                    "name": "mem_status",
                    "arguments": json.dumps({"space_id": SPACE_ID}),
                },
            },
            "expect_ok": True,
        },
        {
            "phase": "before_restart",
            "id": "assert_8080",
            "tool_call": {
                "id": "call_02",
                "type": "function",
                "function": {
                    "name": "mem_assert",
                    "arguments": json.dumps(
                        {
                            "space_id": SPACE_ID,
                            "kind": "state",
                            "subject": "svc:api",
                            "slot": "port",
                            "value": "8080",
                            "witness_kind": "tool_receipt",
                            "evidence_ref": "synth:port-8080",
                        }
                    ),
                },
            },
            "expect_ok": True,
        },
        {
            "phase": "before_restart",
            "id": "supersede_9090",
            "tool_call": {
                "id": "call_03",
                "type": "function",
                "function": {
                    "name": "mem_assert",
                    "arguments": {
                        "space_id": SPACE_ID,
                        "kind": "state",
                        "subject": "svc:api",
                        "slot": "port",
                        "value": "9090",
                        "witness_kind": "tool_receipt",
                        "evidence_ref": "synth:port-9090",
                        "supersedes_id": {"$from": "assert_8080", "path": "atom.atom_id"},
                    },
                },
            },
            "expect_ok": True,
        },
        {
            "phase": "before_restart",
            "id": "compile_9090",
            "tool_call": {
                "id": "call_04",
                "type": "function",
                "function": {
                    "name": "mem_compile",
                    "arguments": json.dumps(
                        {"space_id": SPACE_ID, "query": "svc:api port", "max_tokens": 256}
                    ),
                },
            },
            "expect_ok": True,
        },
        {
            "phase": "before_restart",
            "id": "reject_stale_8080",
            "tool_call": {
                "id": "call_05",
                "type": "function",
                "function": {
                    "name": "mem_assert",
                    "arguments": json.dumps(
                        {
                            "space_id": SPACE_ID,
                            "kind": "state",
                            "subject": "svc:api",
                            "slot": "port",
                            "value": "8080",
                            "witness_kind": "tool_receipt",
                            "evidence_ref": "synth:stale-8080",
                        }
                    ),
                },
            },
            "expect_ok": False,
            "expect_error_contains": "stale resurrection blocked",
        },
        {
            "phase": "before_restart",
            "id": "reject_deref_byte_limit_zero",
            "tool_call": {
                "id": "call_06",
                "type": "function",
                "function": {
                    "name": "mem_deref",
                    "arguments": json.dumps({"space_id": SPACE_ID, "byte_limit": 0}),
                },
            },
            "expect_ok": False,
            "expect_error_contains": "byte_limit",
        },
        {
            "phase": "before_restart",
            "id": "reject_compile_deref_byte_limit_zero",
            "tool_call": {
                "id": "call_07",
                "type": "function",
                "function": {
                    "name": "mem_compile",
                    "arguments": json.dumps(
                        {"space_id": SPACE_ID, "query": "svc:api port", "deref_byte_limit": 0}
                    ),
                },
            },
            "expect_ok": False,
            "expect_error_contains": "deref_byte_limit",
        },
        {
            "phase": "before_restart",
            "id": "reject_missing_state_subject",
            "tool_call": {
                "id": "call_08",
                "type": "function",
                "function": {
                    "name": "mem_assert",
                    "arguments": json.dumps(
                        {
                            "space_id": SPACE_ID,
                            "kind": "state",
                            "slot": "port",
                            "value": "9091",
                        }
                    ),
                },
            },
            "expect_ok": False,
            "expect_error_contains": "subject",
        },
        {
            "phase": "before_restart",
            "id": "conflict_7070",
            "tool_call": {
                "id": "call_09",
                "type": "function",
                "function": {
                    "name": "mem_assert",
                    "arguments": json.dumps(
                        {
                            "space_id": SPACE_ID,
                            "kind": "state",
                            "subject": "svc:api",
                            "slot": "port",
                            "value": "7070",
                            "witness_kind": "tool_receipt",
                            "evidence_ref": "synth:port-7070",
                        }
                    ),
                },
            },
            "expect_ok": True,
        },
        {
            "phase": "after_restart",
            "id": "status_after_restart",
            "tool_call": {
                "id": "call_10",
                "type": "function",
                "function": {
                    "name": "mem_status",
                    "arguments": json.dumps({"space_id": SPACE_ID, "list_contested": True}),
                },
            },
            "expect_ok": True,
        },
        {
            "phase": "after_restart",
            "id": "compile_after_restart",
            "tool_call": {
                "id": "call_11",
                "type": "function",
                "function": {
                    "name": "mem_compile",
                    "arguments": json.dumps(
                        {"space_id": SPACE_ID, "query": "svc:api port", "max_tokens": 256}
                    ),
                },
            },
            "expect_ok": True,
        },
    ]


def _parse_tool_call(tool_call: dict[str, object], outputs: dict[str, object]) -> tuple[str, dict[str, object]]:
    fn = tool_call.get("function")
    if not isinstance(fn, dict):
        raise EvalError("tool_call_invalid")
    name = fn.get("name")
    raw_args = fn.get("arguments")
    if not isinstance(name, str):
        raise EvalError("tool_call_invalid")
    if isinstance(raw_args, str):
        parsed = json.loads(raw_args) if raw_args.strip() else {}
    elif isinstance(raw_args, dict):
        parsed = raw_args
    else:
        raise EvalError("tool_call_args_invalid")
    if not isinstance(parsed, dict):
        raise EvalError("tool_call_args_invalid")
    resolved = _resolve_ref(parsed, outputs)
    assert isinstance(resolved, dict)
    return name, resolved


def run_replay(binary: str, timeout: float) -> dict[str, object]:
    with tempfile.TemporaryDirectory(prefix="norma-tool-eval-") as root:
        env = sanitized_env(root)
        version = validate_binary(binary, env, timeout)
        store = os.path.join(root, "store")
        os.makedirs(store, mode=0o700)

        trajectory = build_replay_trajectory()
        outputs: dict[str, object] = {}
        step_results: list[dict[str, object]] = []
        discovered_tools: list[str] = []

        for phase in ("before_restart", "after_restart"):
            phase_steps = [s for s in trajectory if s["phase"] == phase]
            with McpStdioClient(binary, store, env, timeout) as client:
                mcp_tools = client.list_tools()
                openai_tools = mcp_tools_to_openai_tools(mcp_tools)
                tool_names = [t["function"]["name"] for t in openai_tools]
                if phase == "before_restart":
                    discovered_tools = tool_names
                for step in phase_steps:
                    step_id = str(step["id"])
                    name, args = _parse_tool_call(step["tool_call"], outputs)  # type: ignore[arg-type]
                    ok, payload, raw_text = client.call_tool(name, args)
                    expect_ok = bool(step["expect_ok"])
                    passed = ok == expect_ok
                    err_substr = step.get("expect_error_contains")
                    if not expect_ok and isinstance(err_substr, str):
                        passed = passed and (err_substr in raw_text)
                    outputs[step_id] = payload if ok else {"error_text": raw_text}
                    step_results.append(
                        {
                            "id": step_id,
                            "phase": phase,
                            "tool": name,
                            "expect_ok": expect_ok,
                            "actual_ok": ok,
                            "passed": passed,
                            "error_excerpt": raw_text[:120] if not ok else "",
                        }
                    )

        id_8080 = outputs["assert_8080"]["atom"]["atom_id"]  # type: ignore[index]
        superseded_ids = outputs["supersede_9090"].get("superseded_ids", [])  # type: ignore[union-attr]
        compile_9090_text = str(outputs["compile_9090"].get("full_text", ""))  # type: ignore[union-attr]
        conflict_group = outputs["conflict_7070"].get("contested_conflict_group")  # type: ignore[union-attr]
        conflict_status = outputs["conflict_7070"]["atom"].get("status")  # type: ignore[index]
        status_after = outputs["status_after_restart"]
        compile_after_text = str(outputs["compile_after_restart"].get("full_text", ""))  # type: ignore[union-attr]

        checks = {
            "tools_schema_complete": set(EXPECTED_TOOLS).issubset(set(discovered_tools))
            and len(discovered_tools) == len(EXPECTED_TOOLS),
            "initial_status_empty": outputs["status_initial"].get("total_atoms") == 0,  # type: ignore[union-attr]
            "explicit_supersede_9090": (
                id_8080 in superseded_ids
                and 'svc:api.port = "9090"' in compile_9090_text
                and '"8080"' not in compile_9090_text
            ),
            "negative_rejections_passed": all(
                s["passed"]
                for s in step_results
                if s["id"]
                in (
                    "reject_stale_8080",
                    "reject_deref_byte_limit_zero",
                    "reject_compile_deref_byte_limit_zero",
                    "reject_missing_state_subject",
                )
            ),
            "conflict_7070_captured": bool(conflict_group) and conflict_status == "contested",
            "restart_conflict_persisted": (
                status_after.get("counts_by_status", {}).get("contested") == 2  # type: ignore[union-attr]
                and status_after.get("counts_by_status", {}).get("superseded") == 1  # type: ignore[union-attr]
                and len(status_after.get("contested_atoms", [])) == 2  # type: ignore[union-attr]
                and "!CONFLICT" in compile_after_text
                and "ARBITRATION_REQUIRED" in compile_after_text
            ),
        }
        all_steps_ok = all(bool(s["passed"]) for s in step_results)
        overall_ok = all_steps_ok and all(checks.values())

        return {
            "ok": overall_ok,
            "mode": "replay",
            "binary_version": version,
            "discovered_tools": discovered_tools,
            "checks": checks,
            "summary": {
                "steps_total": len(step_results),
                "steps_passed": sum(1 for s in step_results if s["passed"]),
                "negative_cases_total": sum(1 for s in step_results if not s["expect_ok"]),
                "negative_cases_rejected": sum(
                    1 for s in step_results if not s["expect_ok"] and s["passed"]
                ),
            },
            "steps": step_results,
        }


def resolve_live_config(args: argparse.Namespace) -> tuple[str, str, str]:
    base_url = (
        args.base_url
        or os.environ.get("NORMA_EVAL_BASE_URL")
        or os.environ.get("OPENAI_BASE_URL")
        or "https://api.openai.com/v1"
    ).rstrip("/")
    api_key = os.environ.get("NORMA_EVAL_API_KEY") or os.environ.get("OPENAI_API_KEY") or ""
    model = (
        args.model
        or os.environ.get("NORMA_EVAL_MODEL")
        or os.environ.get("OPENAI_MODEL")
        or ""
    )
    missing: list[str] = []
    if not api_key:
        missing.append("NORMA_EVAL_API_KEY (or OPENAI_API_KEY)")
    if not model:
        missing.append("NORMA_EVAL_MODEL (or OPENAI_MODEL)")
    if missing:
        raise EvalError("missing_live_credentials", ", ".join(missing))
    return base_url, api_key, model


def openai_chat_completion(
    base_url: str,
    api_key: str,
    model: str,
    messages: list[dict[str, object]],
    tools: list[dict[str, object]],
    timeout: float,
) -> dict[str, object]:
    url = f"{base_url}/chat/completions"
    body = json.dumps(
        {
            "model": model,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
            "temperature": 0,
        }
    ).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=body,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {api_key}",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8")
    except urllib.error.HTTPError as exc:
        raise EvalError("live_http_error", f"HTTP {exc.code}") from exc
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        raise EvalError("live_network_error", type(exc).__name__) from exc
    try:
        payload = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise EvalError("live_bad_json") from exc
    choices = payload.get("choices")
    if not isinstance(choices, list) or not choices or not isinstance(choices[0], dict):
        raise EvalError("live_missing_choices")
    msg = choices[0].get("message")
    if not isinstance(msg, dict):
        raise EvalError("live_missing_message")
    return msg


def _run_live_turn(
    base_url: str,
    api_key: str,
    model: str,
    client: McpStdioClient,
    openai_tools: list[dict[str, object]],
    messages: list[dict[str, object]],
    user_prompt: str,
    max_rounds: int,
    timeout: float,
    trace: list[dict[str, object]],
) -> str:
    messages.append({"role": "user", "content": user_prompt})
    for _ in range(max_rounds):
        assistant_msg = openai_chat_completion(
            base_url, api_key, model, messages, openai_tools, timeout
        )
        tool_calls = assistant_msg.get("tool_calls") or []
        messages.append(assistant_msg)
        if not tool_calls:
            return str(assistant_msg.get("content") or "")
        for tc in tool_calls:
            call_id = str(tc.get("id") or "")
            name, parsed_args = _parse_tool_call(tc, {})
            ok, payload, raw_text = client.call_tool(name, parsed_args)
            trace.append({"tool": name, "ok": ok})
            tool_content = (
                json.dumps(payload, ensure_ascii=False)
                if ok
                else json.dumps({"isError": True, "error": raw_text}, ensure_ascii=False)
            )
            messages.append(
                {
                    "role": "tool",
                    "tool_call_id": call_id,
                    "name": name,
                    "content": tool_content,
                }
            )
    raise EvalError("live_max_rounds_exceeded")


def run_live(args: argparse.Namespace) -> dict[str, object]:
    base_url, api_key, model = resolve_live_config(args)
    with tempfile.TemporaryDirectory(prefix="norma-tool-live-") as root:
        env = sanitized_env(root)
        version = validate_binary(args.bin, env, args.timeout)
        store = os.path.join(root, "store")
        os.makedirs(store, mode=0o700)

        trace: list[dict[str, object]] = []
        messages: list[dict[str, object]] = [
            {
                "role": "system",
                "content": (
                    "You are evaluating Norma MCP memory tools on synthetic data in space_id='default'. "
                    "Use only the provided tools. Always pass space_id='default'. "
                    "When replacing an existing port value, pass supersedes_id from the prior atom_id. "
                    "When asked to record an independent conflicting report, omit supersedes_id, frame_id, and read_cut_seq."
                ),
            }
        ]

        with McpStdioClient(args.bin, store, env, args.timeout) as client:
            openai_tools = mcp_tools_to_openai_tools(client.list_tools())
            discovered_tools = [t["function"]["name"] for t in openai_tools]
            _run_live_turn(
                base_url,
                api_key,
                model,
                client,
                openai_tools,
                messages,
                "Check mem_status for space_id='default', then assert state svc:api port='8080' with witness_kind='tool_receipt' and evidence_ref='synth:8080'.",
                args.max_rounds,
                args.timeout,
                trace,
            )
            _run_live_turn(
                base_url,
                api_key,
                model,
                client,
                openai_tools,
                messages,
                "Now supersede svc:api port from 8080 to '9090' using the returned atom_id as supersedes_id (evidence_ref='synth:9090'), then call mem_compile for 'svc:api port'.",
                args.max_rounds,
                args.timeout,
                trace,
            )
            _run_live_turn(
                base_url,
                api_key,
                model,
                client,
                openai_tools,
                messages,
                "Record an independent conflicting report setting svc:api port='7070' (witness_kind='tool_receipt', evidence_ref='synth:7070') WITHOUT supersedes_id, frame_id, or read_cut_seq.",
                args.max_rounds,
                args.timeout,
                trace,
            )

        with McpStdioClient(args.bin, store, env, args.timeout) as client:
            openai_tools = mcp_tools_to_openai_tools(client.list_tools())
            final_reply = _run_live_turn(
                base_url,
                api_key,
                model,
                client,
                openai_tools,
                messages,
                "The MCP server just restarted on the same store. Call mem_status (list_contested=true) and mem_compile for 'svc:api port', then report whether conflict arbitration is required.",
                args.max_rounds,
                args.timeout,
                trace,
            )
            st_ok, st_payload, _ = client.call_tool(
                "mem_status", {"space_id": SPACE_ID, "list_contested": True}
            )
            cp_ok, cp_payload, _ = client.call_tool(
                "mem_compile", {"space_id": SPACE_ID, "query": "svc:api port", "max_tokens": 256}
            )

        st_counts = st_payload.get("counts_by_status", {}) if isinstance(st_payload, dict) else {}
        cp_text = cp_payload.get("full_text", "") if isinstance(cp_payload, dict) else ""
        checks = {
            "tools_schema_complete": set(EXPECTED_TOOLS).issubset(set(discovered_tools)),
            "model_called_tools": len(trace) >= 4,
            "store_has_contested_and_superseded": (
                st_ok
                and st_counts.get("contested") == 2
                and st_counts.get("superseded") == 1
            ),
            "compile_shows_conflict_after_restart": (
                cp_ok and "!CONFLICT" in cp_text and "ARBITRATION_REQUIRED" in cp_text
            ),
        }
        return {
            "ok": all(checks.values()),
            "mode": "live",
            "model": model,
            "binary_version": version,
            "discovered_tools": discovered_tools,
            "checks": checks,
            "summary": {
                "tool_calls_total": len(trace),
                "tool_calls_succeeded": sum(1 for t in trace if t["ok"]),
            },
            "final_reply_excerpt": final_reply[:240],
        }


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Evaluate Norma MCP native tool_calls in offline replay or live OpenAI-compatible mode."
    )
    parser.add_argument("--mode", choices=("replay", "live"), default="replay")
    parser.add_argument("--bin", default=str(DEFAULT_BIN), help="Path to norma binary.")
    parser.add_argument("--base-url", default="", help="Override OpenAI-compatible base URL (live mode).")
    parser.add_argument("--model", default="", help="Override model ID (live mode).")
    parser.add_argument("--max-rounds", type=int, default=6, help="Max tool-call rounds per live turn.")
    parser.add_argument("--timeout", type=float, default=30.0, help="Per-RPC / HTTP timeout in seconds.")
    parser.add_argument("--json", action="store_true", help="Emit structured JSON output.")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        result = run_replay(args.bin, args.timeout) if args.mode == "replay" else run_live(args)
    except EvalError as exc:
        result = {"ok": False, "mode": args.mode, "error": exc.code}
        if exc.detail:
            result["detail"] = exc.detail
    if args.json:
        print(json.dumps(result, indent=2, ensure_ascii=False))
    else:
        status = "PASS" if result.get("ok") else "FAIL"
        print(f"eval_mcp_tool_calling ({result.get('mode')}): {status}")
        if "error" in result:
            print(f"  error: {result['error']} {result.get('detail', '')}".rstrip())
        elif "checks" in result:
            for k, v in result["checks"].items():
                print(f"  {k}: {'ok' if v else 'FAIL'}")
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
