#!/usr/bin/env python3
"""Unit tests for scripts/memory_eval/eval_mcp_tool_calling.py."""

from __future__ import annotations

from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "memory_eval" / "eval_mcp_tool_calling.py"
DEFAULT_BIN = Path(os.environ.get("NORMA_BIN", str(REPO_ROOT / "target" / "release" / "norma")))


def run_eval(args: list[str], env: dict[str, str] | None = None, timeout: int = 60) -> subprocess.CompletedProcess[str]:
    run_env = os.environ.copy()
    for key in (
        "OPENAI_API_KEY",
        "OPENAI_BASE_URL",
        "OPENAI_MODEL",
        "NORMA_EVAL_API_KEY",
        "NORMA_EVAL_BASE_URL",
        "NORMA_EVAL_MODEL",
    ):
        run_env.pop(key, None)
    if env:
        run_env.update(env)
    return subprocess.run(
        [sys.executable, "-B", str(SCRIPT), *args],
        cwd=REPO_ROOT,
        env=run_env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )


class MockOpenAIServer:
    """Minimal OpenAI-compatible /v1/chat/completions mock driving real Norma tool calls."""

    def __init__(self, expected_token: str) -> None:
        self.expected_token = expected_token
        self.seen_auth: list[str] = []
        self.seen_tool_names: list[str] = []
        self.step = 0
        self.atom_8080: str | None = None
        server_ref = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return

            def do_POST(self) -> None:
                if self.path != "/v1/chat/completions":
                    self.send_response(404)
                    self.end_headers()
                    return
                server_ref.seen_auth.append(self.headers.get("Authorization", ""))
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8"))
                if not server_ref.seen_tool_names:
                    server_ref.seen_tool_names = [
                        t["function"]["name"] for t in body.get("tools", [])
                    ]
                messages = body.get("messages", [])
                last_role = messages[-1]["role"] if messages else ""
                for msg in messages:
                    if msg.get("role") == "tool" and msg.get("name") == "mem_assert":
                        payload = json.loads(msg["content"])
                        atom = payload.get("atom")
                        if (
                            isinstance(atom, dict)
                            and atom.get("kind", {}).get("state", {}).get("value", {}).get("literal")
                            == "8080"
                        ):
                            server_ref.atom_8080 = atom["atom_id"]

                reply = server_ref._next_message(last_role)
                encoded = json.dumps({"choices": [{"message": reply}]}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

        self.httpd = HTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    def _next_message(self, last_role: str) -> dict[str, object]:
        if last_role == "tool":
            return {"role": "assistant", "content": "turn complete"}
        self.step += 1
        if self.step == 1:
            return {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": "tc_1",
                        "type": "function",
                        "function": {"name": "mem_status", "arguments": json.dumps({"space_id": "default"})},
                    },
                    {
                        "id": "tc_2",
                        "type": "function",
                        "function": {
                            "name": "mem_assert",
                            "arguments": json.dumps(
                                {
                                    "space_id": "default",
                                    "kind": "state",
                                    "subject": "svc:api",
                                    "slot": "port",
                                    "value": "8080",
                                    "witness_kind": "tool_receipt",
                                    "evidence_ref": "synth:8080",
                                }
                            ),
                        },
                    },
                ],
            }
        if self.step == 2:
            return {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": "tc_3",
                        "type": "function",
                        "function": {
                            "name": "mem_assert",
                            "arguments": json.dumps(
                                {
                                    "space_id": "default",
                                    "kind": "state",
                                    "subject": "svc:api",
                                    "slot": "port",
                                    "value": "9090",
                                    "witness_kind": "tool_receipt",
                                    "evidence_ref": "synth:9090",
                                    "supersedes_id": self.atom_8080,
                                }
                            ),
                        },
                    },
                    {
                        "id": "tc_4",
                        "type": "function",
                        "function": {
                            "name": "mem_compile",
                            "arguments": json.dumps(
                                {"space_id": "default", "query": "svc:api port", "max_tokens": 256}
                            ),
                        },
                    },
                ],
            }
        if self.step == 3:
            return {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": "tc_5",
                        "type": "function",
                        "function": {
                            "name": "mem_assert",
                            "arguments": json.dumps(
                                {
                                    "space_id": "default",
                                    "kind": "state",
                                    "subject": "svc:api",
                                    "slot": "port",
                                    "value": "7070",
                                    "witness_kind": "tool_receipt",
                                    "evidence_ref": "synth:7070",
                                }
                            ),
                        },
                    }
                ],
            }
        return {
            "role": "assistant",
            "content": None,
            "tool_calls": [
                {
                    "id": "tc_6",
                    "type": "function",
                    "function": {
                        "name": "mem_status",
                        "arguments": json.dumps({"space_id": "default", "list_contested": True}),
                    },
                },
                {
                    "id": "tc_7",
                    "type": "function",
                    "function": {
                        "name": "mem_compile",
                        "arguments": json.dumps(
                            {"space_id": "default", "query": "svc:api port", "max_tokens": 256}
                        ),
                    },
                },
            ],
        }

    @property
    def base_url(self) -> str:
        host, port = self.httpd.server_address
        return f"http://{host}:{port}/v1"

    def __enter__(self) -> MockOpenAIServer:
        self.thread.start()
        return self

    def __exit__(self, exc_type: object, exc: object, tb: object) -> bool:
        self.httpd.shutdown()
        self.httpd.server_close()
        return False


class EvalMcpToolCallingTest(unittest.TestCase):
    def test_replay_mode_end_to_end(self) -> None:
        self.assertTrue(DEFAULT_BIN.is_file(), f"missing binary: {DEFAULT_BIN}")
        proc = run_eval(["--mode", "replay", "--bin", str(DEFAULT_BIN), "--json"])
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertNotIn("Traceback", proc.stdout + proc.stderr)
        payload = json.loads(proc.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["mode"], "replay")
        self.assertEqual(len(payload["discovered_tools"]), 7)
        self.assertTrue(all(payload["checks"].values()))
        self.assertEqual(payload["summary"]["negative_cases_total"], 4)
        self.assertEqual(payload["summary"]["negative_cases_rejected"], 4)

    def test_missing_binary_and_missing_live_credentials(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "no-such-norma"
            proc = run_eval(["--mode", "replay", "--bin", str(missing), "--json"])
            self.assertNotEqual(proc.returncode, 0)
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"], "binary_missing")

        proc_live = run_eval(["--mode", "live", "--bin", str(DEFAULT_BIN), "--json"])
        self.assertNotEqual(proc_live.returncode, 0)
        payload_live = json.loads(proc_live.stdout)
        self.assertFalse(payload_live["ok"])
        self.assertEqual(payload_live["error"], "missing_live_credentials")
        self.assertIn("NORMA_EVAL_API_KEY", payload_live["detail"])
        self.assertIn("NORMA_EVAL_MODEL", payload_live["detail"])

    def test_mock_openai_endpoint_and_no_token_leak(self) -> None:
        self.assertTrue(DEFAULT_BIN.is_file(), f"missing binary: {DEFAULT_BIN}")
        canary_secret = "sk-synthetic-canary-secret-never-print"
        with MockOpenAIServer(canary_secret) as mock_srv:
            proc = run_eval(
                ["--mode", "live", "--bin", str(DEFAULT_BIN), "--json"],
                env={
                    "NORMA_EVAL_BASE_URL": mock_srv.base_url,
                    "NORMA_EVAL_API_KEY": canary_secret,
                    "NORMA_EVAL_MODEL": "synthetic-mock-model",
                },
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            combined = proc.stdout + proc.stderr
            self.assertNotIn(canary_secret, combined)
            self.assertNotIn("Traceback", combined)
            payload = json.loads(proc.stdout)
            self.assertTrue(payload["ok"])
            self.assertEqual(payload["mode"], "live")
            self.assertEqual(payload["model"], "synthetic-mock-model")
            self.assertTrue(all(payload["checks"].values()))
            self.assertEqual(len(mock_srv.seen_tool_names), 7)
            self.assertTrue(all(h == f"Bearer {canary_secret}" for h in mock_srv.seen_auth))


if __name__ == "__main__":
    unittest.main()
