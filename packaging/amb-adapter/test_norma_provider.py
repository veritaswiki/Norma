#!/usr/bin/env python3
"""Deterministic regression tests for packaging/amb-adapter/norma_provider.py."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
import textwrap
import time
import unittest

ADAPTER_DIR = Path(__file__).resolve().parent
if str(ADAPTER_DIR) not in sys.path:
    sys.path.insert(0, str(ADAPTER_DIR))

from norma_provider import (  # noqa: E402
    DEFAULT_DURABILITY,
    DEFAULT_MAX_SHARDS,
    DEFAULT_MAX_TOKENS,
    DEFAULT_UDS_BATCH_MAX_BYTES,
    DEFAULT_UDS_BATCH_MAX_ITEMS,
    Document,
    NormaMcpProcess,
    NormaMemoryProvider,
    NormaProviderConfig,
    NormaUdsAmbProvider,
    QuestionReceipt,
    ReceiptWriter,
    TokenUsage,
    _extract_documents_from_compile_payload,
    compute_dataset_hash,
    extract_iso_date,
    format_document_content,
    pack_documents_to_budget,
    slice_document_exact,
    summarize_jsonl,
)
from norma_uds_amb import _CompactSliceIndex  # noqa: E402
import norma_uds_amb  # noqa: E402
from norma_uds_text import AmbDocument  # noqa: E402
from unittest import mock


MOCK_STDERR_FLOOD_SERVER = textwrap.dedent(
    """\
    import json
    import sys

    STDERR_CHUNK = ("E" * 1023 + "\\n")

    def emit_stderr(kib):
        for _ in range(kib):
            sys.stderr.write(STDERR_CHUNK)
        sys.stderr.flush()

    # Emit 64 KiB on startup before reading stdin (would deadlock an undrained pipe).
    emit_stderr(64)

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        req = json.loads(line)
        req_id = req.get("id")
        method = req.get("method")
        # Emit another 32 KiB per request so total easily exceeds 128 KiB.
        emit_stderr(32)
        if method == "initialize":
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "serverInfo": {"name": "mock-norma-flood", "version": "0.1.0"},
                },
            }
        elif method == "tools/call":
            params = req.get("params", {})
            tool_name = params.get("name")
            arguments = params.get("arguments", {})
            payload = {
                "tool": tool_name,
                "echo_query": arguments.get("query", ""),
                "full_text": "RAW_FULL_TEXT_SHOULD_NOT_LEAK",
                "documents": [
                    {
                        "doc_id": "d-1",
                        "content": "User bought a vintage Leica camera at the market.",
                        "timestamp": "2023-03-25T10:15:00Z",
                        "score": 0.98,
                    },
                    {
                        "doc_id": "d-2",
                        "content": "[2023-04-02] User renewed studio lease.",
                        "timestamp": "2023-04-02",
                        "score": 0.72,
                    },
                ],
            }
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "isError": False,
                    "content": [{"type": "text", "text": json.dumps(payload)}],
                },
            }
        else:
            resp = {"jsonrpc": "2.0", "id": req_id, "result": {}}
        sys.stdout.write(json.dumps(resp) + "\\n")
        sys.stdout.flush()
    """
)


class NormaAmbAdapterTests(unittest.TestCase):
    def test_stderr_128kib_stress_no_deadlock_and_cleanup(self) -> None:
        """Mock subprocess floods >= 128 KiB to stderr while serving requests.

        Asserts completion in < 5s without deadlock, exact JSON-RPC message
        boundaries, exit code 0, and automatic removal of serve.stderr.log.
        """
        with tempfile.TemporaryDirectory(prefix="norma-amb-stress-") as tmp:
            work_dir = Path(tmp)
            script = work_dir / "mock_server.py"
            script.write_text(MOCK_STDERR_FLOOD_SERVER, encoding="utf-8")

            t0 = time.monotonic()
            proc = NormaMcpProcess(
                [sys.executable, "-u", str(script)],
                work_dir=work_dir,
                timeout_s=5.0,
            )
            try:
                proc.start()
                init_resp = proc.initialize()
                self.assertEqual(init_resp["id"], 1)
                self.assertEqual(
                    init_resp["result"]["serverInfo"]["name"], "mock-norma-flood"
                )

                for i in range(4):
                    q = f"query-boundary-{i}"
                    res = proc.call_tool("mem_compile", {"query": q})
                    self.assertEqual(res["echo_query"], q)

                # 64 KiB startup + 5 requests * 32 KiB = 224 KiB >= 128 KiB.
                self.assertTrue(proc.stderr_log_path.exists())
                stderr_size = proc.stderr_log_path.stat().st_size
                self.assertGreaterEqual(stderr_size, 128 * 1024)
            finally:
                exit_code = proc.close()

            elapsed = time.monotonic() - t0
            self.assertLess(elapsed, 5.0, f"128 KiB stderr stress took {elapsed:.2f}s")
            self.assertEqual(exit_code, 0)
            self.assertFalse(
                proc.stderr_log_path.exists(),
                "serve.stderr.log must be removed automatically on close",
            )

    def test_strict_fair_default_raw_response_is_none(self) -> None:
        """NORMA_AMB_RETURN_RAW defaults to 0 and never falls back to raw_response."""
        old_val = os.environ.pop("NORMA_AMB_RETURN_RAW", None)
        try:
            cfg = NormaProviderConfig.from_env()
            self.assertFalse(cfg.return_raw)
            self.assertLessEqual(cfg.max_tokens, DEFAULT_MAX_TOKENS)
        finally:
            if old_val is not None:
                os.environ["NORMA_AMB_RETURN_RAW"] = old_val

        with tempfile.TemporaryDirectory(prefix="norma-amb-fair-") as tmp:
            work_dir = Path(tmp)
            script = work_dir / "mock_server.py"
            script.write_text(MOCK_STDERR_FLOOD_SERVER, encoding="utf-8")

            provider = NormaMemoryProvider(
                NormaProviderConfig(data_dir=work_dir, return_raw=False),
                command_override=[sys.executable, "-u", str(script)],
            )
            try:
                result = provider.search(
                    "What did I buy two months ago?",
                    question_date="2023-05-25",
                )
                self.assertIsNone(result.raw_response)
                self.assertGreaterEqual(len(result.documents), 2)
                self.assertLessEqual(result.retrieval_tokens, DEFAULT_MAX_TOKENS)
            finally:
                provider.close()

            # Explicit opt-in NORMA_AMB_RETURN_RAW=1 returns raw_response.
            opt_in_provider = NormaMemoryProvider(
                NormaProviderConfig(data_dir=work_dir, return_raw=True),
                command_override=[sys.executable, "-u", str(script)],
            )
            try:
                opt_in_res = opt_in_provider.search("What did I buy?")
                self.assertEqual(
                    opt_in_res.raw_response, "RAW_FULL_TEXT_SHOULD_NOT_LEAK"
                )
            finally:
                opt_in_provider.close()

    def test_timeline_date_prefix_on_first_line_and_budget_cap(self) -> None:
        """Returned Document.content carries `[YYYY-MM-DD]` on line 1 without leaking raw_response."""
        self.assertEqual(extract_iso_date("2023-05-25T14:30:00Z"), "2023-05-25")
        self.assertEqual(extract_iso_date(1_684_972_800_000), "2023-05-25")
        self.assertEqual(
            format_document_content("Bought a Leica camera.", "2023-03-25T10:15:00Z"),
            "[2023-03-25] Bought a Leica camera.",
        )
        # Idempotent when already prefixed.
        self.assertEqual(
            format_document_content("[2023-04-02] Renewed lease.", "2023-04-02"),
            "[2023-04-02] Renewed lease.",
        )

        with tempfile.TemporaryDirectory(prefix="norma-amb-date-") as tmp:
            work_dir = Path(tmp)
            script = work_dir / "mock_server.py"
            script.write_text(MOCK_STDERR_FLOOD_SERVER, encoding="utf-8")

            with NormaMemoryProvider(
                NormaProviderConfig(data_dir=work_dir, max_tokens=4400, return_raw=False),
                command_override=[sys.executable, "-u", str(script)],
            ) as provider:
                res = provider.search("Leica camera", question_date="2023-05-25")
                self.assertIsNone(res.raw_response)
                self.assertEqual(len(res.documents), 2)
                first_line_0 = res.documents[0].content.splitlines()[0]
                first_line_1 = res.documents[1].content.splitlines()[0]
                self.assertTrue(
                    first_line_0.startswith("[2023-03-25] "),
                    f"expected [2023-03-25] prefix, got: {first_line_0!r}",
                )
                self.assertTrue(
                    first_line_1.startswith("[2023-04-02] "),
                    f"expected [2023-04-02] prefix, got: {first_line_1!r}",
                )
                self.assertFalse(first_line_1.startswith("[2023-04-02] [2023-04-02]"))

        # Budget cap enforcement.
        big_docs = [
            Document(doc_id=f"b-{i}", content="word " * 500, timestamp=f"2023-05-{(i % 28) + 1:02d}")
            for i in range(20)
        ]
        packed, used = pack_documents_to_budget(big_docs, max_tokens=1000)
        self.assertLessEqual(used, 1000)
        self.assertGreater(len(packed), 0)
        self.assertTrue(packed[0].content.startswith("[2023-05-01] "))

    def test_jsonl_receipt_contract_and_percentiles(self) -> None:
        """JSONL receipt writer enforces fairness contract and computes p50/p95 + token stats."""
        with tempfile.TemporaryDirectory(prefix="norma-amb-receipt-") as tmp:
            receipt_path = Path(tmp) / "receipts.jsonl"
            snap_hash = compute_dataset_hash('{"dataset":"synthetic-amb","items":5}')
            self.assertTrue(snap_hash.startswith("sha256:"))

            writer = ReceiptWriter(receipt_path, require_fair=True)
            latencies = [12.0, 25.0, 40.0, 55.0, 120.0]
            gate_cfg = {"G0": "fair-none", "G1": "date-prefix", "G2": 4400, "G3": "stderr-file"}

            for idx, lat in enumerate(latencies):
                writer.append(
                    QuestionReceipt(
                        dataset_snapshot_hash=snap_hash,
                        question_index=idx,
                        question_id=f"q-{idx:03d}",
                        model_version="norma-0.4.2",
                        prompt_version="amb-prompt-v1",
                        gate_config=gate_cfg,
                        raw_response_is_none=True,
                        tokens=TokenUsage(retrieval=300 + idx * 10, prompt=500, completion=80),
                        latency_ms=lat,
                        error_count=1 if idx == 4 else 0,
                        retry_count=2 if idx == 4 else 0,
                    )
                )

            # Fairness guard rejects raw_response_is_none=False.
            with self.assertRaises(ValueError):
                writer.append(
                    QuestionReceipt(
                        dataset_snapshot_hash=snap_hash,
                        question_index=99,
                        question_id="q-bad",
                        model_version="norma-0.4.2",
                        prompt_version="amb-prompt-v1",
                        gate_config=gate_cfg,
                        raw_response_is_none=False,
                        tokens=TokenUsage(retrieval=100, prompt=100, completion=10),
                        latency_ms=10.0,
                    )
                )

            lines = receipt_path.read_text(encoding="utf-8").splitlines()
            self.assertEqual(len(lines), 5)
            first = json.loads(lines[0])
            self.assertEqual(first["dataset_snapshot_hash"], snap_hash)
            self.assertEqual(first["question_index"], 0)
            self.assertEqual(first["model_version"], "norma-0.4.2")
            self.assertEqual(first["prompt_version"], "amb-prompt-v1")
            self.assertEqual(first["gate_config"], gate_cfg)
            self.assertTrue(first["raw_response_is_none"])
            self.assertEqual(first["tokens"]["total"], 300 + 500 + 80)

            summary = summarize_jsonl(receipt_path)
            self.assertEqual(summary["count"], 5)
            self.assertTrue(summary["raw_response_is_none_all"])
            self.assertEqual(summary["latency_p50_ms"], 40.0)
            self.assertEqual(summary["latency_p95_ms"], 120.0)
            self.assertEqual(summary["error_count"], 1)
            self.assertEqual(summary["retry_count"], 2)
            self.assertEqual(summary["tokens"]["retrieval"], sum(300 + i * 10 for i in range(5)))
            self.assertEqual(summary["tokens"]["prompt"], 2500)
            self.assertEqual(summary["tokens"]["completion"], 400)
            self.assertEqual(summary["tokens"]["total"], summary["tokens"]["retrieval"] + 2900)

    def test_no_timestamp_no_body_date_promotion_and_real_full_text_frame_tags(self) -> None:
        """Missing doc.timestamp never promotes body dates; real full_text drops frame tags without double-prefixing."""
        no_ts_doc = Document(
            doc_id="no-ts-1",
            content="We discussed the 2023-05-01 release schedule in Paris.",
            timestamp=None,
        )
        packed, _ = pack_documents_to_budget([no_ts_doc], max_tokens=DEFAULT_MAX_TOKENS)
        self.assertEqual(len(packed), 1)
        self.assertEqual(
            packed[0].content,
            "We discussed the 2023-05-01 release schedule in Paris.",
        )
        self.assertIsNone(packed[0].timestamp)

        # Atom line already containing embedded `[YYYY-MM-DD |` is not double-prefixed.
        atom_line = '[S] session:s1:user.content = "[2023-03-25 | s1 | user] Bought Leica."'
        self.assertEqual(format_document_content(atom_line, "2023-03-25"), atom_line)

        # Realistic `norma mcp` mem_compile full_text payload (no `documents` array).
        real_compile_payload = {
            "full_text": "\n".join(
                [
                    "[FROZEN_PREFIX]",
                    "space_anchor=amb base_seq=12",
                    "[/FROZEN_PREFIX]",
                    "[SCOPED_DELTA]",
                    '[S] session:s1:user.content = "[2023-03-25 | s1 | user] Bought vintage Leica."',
                    "[2023-04-02] Renewed studio lease.",
                    "Plain note mentioning 2023-05-01 without timestamp metadata.",
                    "[/SCOPED_DELTA]",
                    "[LAZY_HANDLES]",
                    "[/LAZY_HANDLES]",
                ]
            )
        }
        extracted = _extract_documents_from_compile_payload(real_compile_payload)
        packed_real, used_tokens = pack_documents_to_budget(
            extracted, max_tokens=DEFAULT_MAX_TOKENS
        )
        self.assertLessEqual(used_tokens, DEFAULT_MAX_TOKENS)
        contents = [d.content for d in packed_real]
        for tag in (
            "[FROZEN_PREFIX]",
            "[/FROZEN_PREFIX]",
            "[SCOPED_DELTA]",
            "[/SCOPED_DELTA]",
            "[LAZY_HANDLES]",
            "[/LAZY_HANDLES]",
        ):
            self.assertNotIn(tag, contents)
        self.assertIn(
            '[S] session:s1:user.content = "[2023-03-25 | s1 | user] Bought vintage Leica."',
            contents,
        )
        self.assertIn("[2023-04-02] Renewed studio lease.", contents)
        self.assertIn(
            "Plain note mentioning 2023-05-01 without timestamp metadata.",
            contents,
        )
        for line in contents:
            self.assertFalse(line.startswith("[2023-03-25] [S]"))
            self.assertFalse(line.startswith("[2023-04-02] [2023-04-02]"))
            self.assertFalse(line.startswith("[2023-05-01] Plain note"))

    def test_start_failure_cleans_up_owned_temp_dir(self) -> None:
        """NormaMcpProcess.start() cleans up owned temp dir when Popen raises."""
        proc = NormaMcpProcess(["/nonexistent-norma-binary-for-test"], work_dir=None)
        owned_dir = proc._work_dir
        self.assertTrue(owned_dir.exists())
        with self.assertRaises(OSError):
            proc.start()
        self.assertFalse(owned_dir.exists())

    def test_uds_bulk_ingest_single_space_defaults_and_serve_command(self) -> None:
        """NormaUdsAmbProvider defaults to single-space BulkIngest UDS with 8192/12MiB batches."""
        self.assertEqual(DEFAULT_DURABILITY, "bulk-ingest")
        self.assertEqual(DEFAULT_MAX_SHARDS, 1)
        self.assertEqual(DEFAULT_UDS_BATCH_MAX_ITEMS, 8192)
        self.assertEqual(DEFAULT_UDS_BATCH_MAX_BYTES, 12 * 1024 * 1024)
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            prov = NormaUdsAmbProvider(norma_bin=fake_bin)
            cmd = prov.build_serve_command(Path(tmp) / "store", Path(tmp) / "n.sock")
            self.assertEqual(
                cmd,
                [
                    str(fake_bin),
                    "--durability",
                    "bulk-ingest",
                    "--data-dir",
                    str(Path(tmp) / "store"),
                    "serve",
                    "--uds",
                    str(Path(tmp) / "n.sock"),
                    "--max-in-flight",
                    "64",
                ],
            )

    def test_slice_document_exact_and_compact_slice_index(self) -> None:
        """Exact verbatim slicing covers every non-whitespace paragraph with zero unplaced chars."""
        long_para = " ".join(f"clause_{i}_obligation_section" for i in range(180))
        doc = f"Header paragraph.\n\n{long_para}\n\nTail clause with CJK 测试内容."
        spans = slice_document_exact(doc, max_atom_tokens=195)
        self.assertGreaterEqual(len(spans), 3)
        prev_end = 0
        for s, e in spans:
            self.assertGreaterEqual(s, prev_end)
            self.assertLess(s, e)
            piece = doc[s:e]
            self.assertEqual(piece, piece.strip())
            self.assertIn(piece, doc)
            prev_end = e

        idx = _CompactSliceIndex()
        a0 = idx.append("sp\x00docA", 0)
        a1 = idx.append("sp\x00docA", 1)
        a2 = idx.append("sp\x00docB", 7)
        self.assertEqual(len(idx), 3)
        self.assertEqual(idx.get(a0), ("sp\x00docA", 0))
        self.assertEqual(idx.get(a1), ("sp\x00docA", 1))
        self.assertEqual(idx.get(a2), ("sp\x00docB", 7))
        self.assertIsNone(idx.get("amb_ffffffff"))
        self.assertIsNone(idx.get("other_id"))
        idx.clear()
        self.assertEqual(len(idx), 0)

    def test_uds_multiple_ingest_calls_do_not_overwrite_doc_slots(self) -> None:
        """Incremental ingest() calls allocate monotonic d:{idx} slots until _reset_registry()."""
        captured_batches: list[list[dict[str, object]]] = []

        def fake_uds_call(
            sock_path: Path,
            opcode: int,
            payload: dict[str, object],
            *,
            request_id: int = 1,
            timeout: float = 30.0,
        ) -> tuple[int, dict[str, object]]:
            del sock_path, request_id, timeout
            if opcode == norma_uds_amb.UDS_OPCODE_ASSERT_BATCH:
                items = payload.get("items")
                assert isinstance(items, list)
                captured_batches.append(items)
                return 0, {"elapsed_ms": 0.5}
            return 0, {"soa_meta_rebuilds": 0, "checkpoints_completed": 0}

        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            prov = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="uds")
            prov.prepare(Path(tmp) / "store", reset=True)
            fake_sock = Path(tmp) / "fake.sock"
            with (
                mock.patch.object(prov, "_start_uds", return_value=fake_sock),
                mock.patch.object(prov, "_stop_uds"),
                mock.patch.object(norma_uds_amb, "_uds_call", side_effect=fake_uds_call),
            ):
                prov.ingest(
                    [
                        AmbDocument(id="doc-a", content="First document.", user_id="u1"),
                        AmbDocument(id="doc-b", content="Second document.", user_id="u1"),
                    ]
                )
                prov.ingest(
                    [
                        AmbDocument(id="doc-c", content="Third document.", user_id="u1"),
                        AmbDocument(id="doc-d", content="Fourth document.", user_id="u1"),
                    ]
                )
                first_subjects = [item["subject"] for item in captured_batches[0]]
                second_subjects = [item["subject"] for item in captured_batches[1]]
                first_refs = [item["evidence_ref"] for item in captured_batches[0]]
                second_refs = [item["evidence_ref"] for item in captured_batches[1]]
                self.assertEqual(first_subjects, ["d:0", "d:1"])
                self.assertEqual(second_subjects, ["d:2", "d:3"])
                self.assertEqual(first_refs, ["amb:0", "amb:1"])
                self.assertEqual(second_refs, ["amb:2", "amb:3"])

                # prepare() invokes _reset_registry() and resets the counter to 0.
                prov.prepare(Path(tmp) / "store2", reset=True)
                prov.ingest(
                    [AmbDocument(id="doc-e", content="Reset document.", user_id="u1")]
                )
                reset_subjects = [item["subject"] for item in captured_batches[2]]
                self.assertEqual(reset_subjects, ["d:0"])

    def test_uds_max_shards_rejects_unsupported_values(self) -> None:
        """NormaUdsAmbProvider explicitly rejects unsupported max_shards values."""
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            prov = NormaUdsAmbProvider(norma_bin=fake_bin, max_shards=1)
            self.assertEqual(prov._max_shards, 1)
            for bad in (0, -1, 2, 4, True):
                with self.assertRaises(ValueError):
                    NormaUdsAmbProvider(norma_bin=fake_bin, max_shards=bad)

    def test_uds_start_failure_and_timeout_clean_up_resources(self) -> None:
        """_start_uds closes stderr_file, kills timed-out proc on TimeoutExpired, and removes sock_dir."""
        import hashlib
        import subprocess as sp

        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            store_dir = Path(tmp) / "store"
            sock_hash = hashlib.blake2b(
                str(store_dir.resolve()).encode("utf-8"), digest_size=8
            ).hexdigest()
            expected_sock_dir = Path("/tmp") / f"norma_amb_{os.getpid()}_{sock_hash}"

            # Case 1: Popen raises OSError -> stderr file closed and sock_dir cleaned up.
            prov = NormaUdsAmbProvider(norma_bin=fake_bin)
            prov.prepare(store_dir, reset=True)
            opened_files: list[object] = []
            real_open = open

            def tracking_open(*args: object, **kwargs: object) -> object:
                fh = real_open(*args, **kwargs)  # type: ignore[call-overload]
                opened_files.append(fh)
                return fh

            with (
                mock.patch.object(
                    prov,
                    "build_serve_command",
                    return_value=["/nonexistent-norma-uds-binary-for-test"],
                ),
                mock.patch("builtins.open", side_effect=tracking_open),
            ):
                with self.assertRaises(OSError):
                    prov._start_uds()
            self.assertEqual(len(opened_files), 1)
            self.assertTrue(getattr(opened_files[0], "closed", False))
            self.assertFalse(expected_sock_dir.exists())

            # Case 2: startup timeout + wait TimeoutExpired -> kill(), close stderr, remove sock_dir.
            opened_files.clear()
            prov2 = NormaUdsAmbProvider(norma_bin=fake_bin)
            prov2.prepare(store_dir, reset=True)
            prov2._start_timeout_s = 0.01

            fake_proc = mock.MagicMock()
            fake_proc.poll.return_value = None
            fake_proc.wait.side_effect = [sp.TimeoutExpired(cmd=["norma"], timeout=5), -9]

            with (
                mock.patch.object(norma_uds_amb.subprocess, "Popen", return_value=fake_proc),
                mock.patch("builtins.open", side_effect=tracking_open),
            ):
                with self.assertRaisesRegex(RuntimeError, "Timed out waiting for norma UDS"):
                    prov2._start_uds()
            fake_proc.terminate.assert_called_once()
            fake_proc.kill.assert_called_once()
            self.assertEqual(fake_proc.wait.call_count, 2)
            self.assertEqual(len(opened_files), 1)
            self.assertTrue(getattr(opened_files[0], "closed", False))
            self.assertFalse(expected_sock_dir.exists())


if __name__ == "__main__":
    unittest.main()
