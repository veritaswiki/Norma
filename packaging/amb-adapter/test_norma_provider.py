#!/usr/bin/env python3
"""Deterministic regression and live-binary tests for packaging/amb-adapter."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
import textwrap
import threading
import time
import unittest
from unittest import mock

ADAPTER_DIR = Path(__file__).resolve().parent
REPO_ROOT = ADAPTER_DIR.parents[1]
if str(ADAPTER_DIR) not in sys.path:
    sys.path.insert(0, str(ADAPTER_DIR))

from norma_provider import (  # noqa: E402
    DEFAULT_DURABILITY,
    DEFAULT_MAX_SHARDS,
    DEFAULT_MAX_TOKENS,
    DEFAULT_UDS_BATCH_MAX_BYTES,
    DEFAULT_UDS_BATCH_MAX_ITEMS,
    MAX_ALLOWED_TOKENS,
    Document,
    NormaBatchAmbProvider,
    NormaMcpProcess,
    NormaMemoryProvider,
    NormaProcessError,
    NormaProviderConfig,
    NormaUdsAmbProvider,
    QuestionReceipt,
    ReceiptWriter,
    TokenUsage,
    _extract_documents_from_compile_payload,
    _extract_documents_from_project_payload,
    compute_dataset_hash,
    extract_iso_date,
    format_document_content,
    pack_documents_to_budget,
    slice_document_exact,
    summarize_jsonl,
)
import norma_uds_amb  # noqa: E402
from norma_uds_amb import _CompactSliceIndex  # noqa: E402
from norma_uds_text import AmbDocument  # noqa: E402


def _find_live_norma_bin() -> Path | None:
    env_bin = os.environ.get("NORMA_BIN")
    candidates = [Path(env_bin)] if env_bin else []
    candidates.append(REPO_ROOT / "target" / "release" / "norma")
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    return None


MOCK_STDERR_FLOOD_SERVER = textwrap.dedent(
    """\
    import json
    import sys

    STDERR_CHUNK = ("E" * 1023 + "\\n")

    def emit_stderr(kib):
        for _ in range(kib):
            sys.stderr.write(STDERR_CHUNK)
        sys.stderr.flush()

    def handle_one(req):
        req_id = req.get("id")
        method = req.get("method")
        if method == "initialize":
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "serverInfo": {"name": "mock-norma-flood", "version": "2.0.0"},
                },
            }
        if method == "tools/call":
            params = req.get("params", {})
            tool_name = params.get("name")
            arguments = params.get("arguments", {})
            if tool_name == "mem_claim":
                payload = {
                    "claim": {
                        "id": f"c3:{req_id:064x}",
                        "slot": arguments.get("slot", ""),
                    },
                    "status": "active",
                }
            else:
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
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "isError": False,
                    "content": [{"type": "text", "text": json.dumps(payload)}],
                },
            }
        return {"jsonrpc": "2.0", "id": req_id, "result": {}}

    # Emit 64 KiB on startup before reading stdin (would deadlock an undrained pipe).
    emit_stderr(64)

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        parsed = json.loads(line)
        # Emit another 32 KiB per line so total easily exceeds 128 KiB.
        emit_stderr(32)
        if isinstance(parsed, list):
            resp = [handle_one(item) for item in parsed]
        else:
            resp = handle_one(parsed)
        sys.stdout.write(json.dumps(resp) + "\\n")
        sys.stdout.flush()
    """
)


class NormaAmbAdapterTests(unittest.TestCase):
    def test_stderr_128kib_stress_no_deadlock_batch_and_cleanup(self) -> None:
        """Mock subprocess floods >= 128 KiB to stderr while serving single + batch requests."""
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
                    res = proc.call_tool("mem_project", {"query": q})
                    self.assertEqual(res["echo_query"], q)
                    self.assertEqual(res["tool"], "mem_project")

                batch_calls = [
                    ("mem_claim", {"space": "amb", "slot": f"d:0.amb_{i:08x}", "value": f"v-{i}"})
                    for i in range(40)
                ]
                batch_res = proc.call_tools_batch(batch_calls)
                self.assertEqual(len(batch_res), 40)
                self.assertEqual(batch_res[0]["claim"]["slot"], "d:0.amb_00000000")
                self.assertEqual(batch_res[39]["claim"]["slot"], "d:0.amb_00000027")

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
            self.assertEqual(MAX_ALLOWED_TOKENS, 16384)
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
                self.assertEqual(result.metadata.get("question_date"), "2023-05-25")
            finally:
                provider.close()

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
                self.assertTrue(first_line_0.startswith("[2023-03-25] "))
                self.assertTrue(first_line_1.startswith("[2023-04-02] "))
                self.assertFalse(first_line_1.startswith("[2023-04-02] [2023-04-02]"))

        big_docs = [
            Document(
                doc_id=f"b-{i}",
                content="word " * 500,
                timestamp=f"2023-05-{(i % 28) + 1:02d}",
            )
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
                        model_version="norma-2.0.0",
                        prompt_version="amb-prompt-v2",
                        gate_config=gate_cfg,
                        raw_response_is_none=True,
                        tokens=TokenUsage(retrieval=300 + idx * 10, prompt=500, completion=80),
                        latency_ms=lat,
                        error_count=1 if idx == 4 else 0,
                        retry_count=2 if idx == 4 else 0,
                    )
                )

            with self.assertRaises(ValueError):
                writer.append(
                    QuestionReceipt(
                        dataset_snapshot_hash=snap_hash,
                        question_index=99,
                        question_id="q-bad",
                        model_version="norma-2.0.0",
                        prompt_version="amb-prompt-v2",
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
            self.assertEqual(first["model_version"], "norma-2.0.0")
            self.assertTrue(first["raw_response_is_none"])
            self.assertEqual(first["tokens"]["total"], 300 + 500 + 80)

            summary = summarize_jsonl(receipt_path)
            self.assertEqual(summary["count"], 5)
            self.assertTrue(summary["raw_response_is_none_all"])
            self.assertEqual(summary["latency_p50_ms"], 40.0)
            self.assertEqual(summary["latency_p95_ms"], 120.0)
            self.assertEqual(summary["error_count"], 1)
            self.assertEqual(summary["retry_count"], 2)

    def test_norm2_and_legacy_full_text_frame_tags(self) -> None:
        """NORM/2 and legacy frame tags are stripped cleanly while unwrapping NORM/2 fact claims."""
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

        norm2_payload = {
            "full_text": "\n".join(
                [
                    "=== NORM/2 prefix_hash=b3:0123456789abcdef ===",
                    "[ACTIVE_TRUTHS]",
                    '[c3:abcd1234 E2] session:s1:user.doc_d1 = "[2023-03-25] Bought vintage Leica."',
                    "[/ACTIVE_TRUTHS]",
                    "[DELTA_SINCE seq=5]",
                    "[/DELTA_SINCE]",
                    "[LAZY_HANDLES]",
                    "[/LAZY_HANDLES]",
                    "[SCOPED_DELTA]",
                    "[2023-04-02] Renewed studio lease.",
                    "Plain note mentioning 2023-05-01 without timestamp metadata.",
                    "[/SCOPED_DELTA]",
                ]
            ),
            "hits": [
                {
                    "id": "c3:abcd123400000000",
                    "slot": "session:s1:user.doc_d1",
                    "score_milli": 4250,
                    "channels": ["exact", "bm25"],
                }
            ],
        }
        extracted = _extract_documents_from_project_payload(norm2_payload)
        self.assertIs(_extract_documents_from_compile_payload, _extract_documents_from_project_payload)
        self.assertEqual(len(extracted), 1)
        self.assertEqual(extracted[0].doc_id, "d1")
        self.assertEqual(extracted[0].session_id, "s1")
        self.assertEqual(extracted[0].role, "user")
        self.assertEqual(extracted[0].timestamp, "2023-03-25")
        self.assertEqual(extracted[0].content, "[2023-03-25] Bought vintage Leica.")
        self.assertAlmostEqual(extracted[0].score, 4.25)

        no_hits_payload = {"full_text": norm2_payload["full_text"]}
        extracted_all = _extract_documents_from_project_payload(no_hits_payload)
        contents = [d.content for d in extracted_all]
        for tag in (
            "[ACTIVE_TRUTHS]",
            "[/ACTIVE_TRUTHS]",
            "[DELTA_SINCE seq=5]",
            "[/DELTA_SINCE]",
            "[LAZY_HANDLES]",
            "[/LAZY_HANDLES]",
            "[SCOPED_DELTA]",
            "[/SCOPED_DELTA]",
        ):
            self.assertNotIn(tag, contents)
        self.assertIn("[2023-03-25] Bought vintage Leica.", contents)
        self.assertIn("[2023-04-02] Renewed studio lease.", contents)
        self.assertIn(
            "Plain note mentioning 2023-05-01 without timestamp metadata.",
            contents,
        )

    def test_start_failure_cleans_up_owned_temp_dir(self) -> None:
        """NormaMcpProcess.start() cleans up owned temp dir when Popen raises."""
        proc = NormaMcpProcess(["/nonexistent-norma-binary-for-test"], work_dir=None)
        owned_dir = proc._work_dir
        self.assertTrue(owned_dir.exists())
        with self.assertRaises(OSError):
            proc.start()
        self.assertFalse(owned_dir.exists())

    def test_v2_bulk_mcp_defaults_and_command(self) -> None:
        """NormaUdsAmbProvider defaults to single-space Norma v2 bulk MCP with 32-item JSON-RPC batches."""
        self.assertIs(NormaBatchAmbProvider, NormaUdsAmbProvider)
        self.assertEqual(DEFAULT_DURABILITY, "bulk")
        self.assertEqual(DEFAULT_MAX_SHARDS, 1)
        self.assertEqual(DEFAULT_UDS_BATCH_MAX_ITEMS, 32)
        self.assertEqual(DEFAULT_UDS_BATCH_MAX_BYTES, 220 * 1024)
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            prov = NormaUdsAmbProvider(norma_bin=fake_bin, durability="bulk-ingest")
            cmd = prov.build_serve_command(Path(tmp) / "store")
            self.assertEqual(
                cmd,
                [
                    str(fake_bin),
                    "--data-dir",
                    str(Path(tmp) / "store"),
                    "mcp",
                    "--durability",
                    "bulk",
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

    def test_multiple_ingest_calls_do_not_overwrite_doc_slots(self) -> None:
        """Incremental ingest() calls allocate monotonic d:{idx}.amb_{seq:08x} slots until prepare()."""
        captured_batches: list[list[dict[str, object]]] = []

        def fake_send_batch(
            _proc: object, batch_items: list[dict[str, object]]
        ) -> list[dict[str, object]]:
            captured_batches.append(list(batch_items))
            return [{"claim": {"id": f"c3:{i:064x}"}} for i in range(len(batch_items))]

        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            prov = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="mcp")
            prov.prepare(Path(tmp) / "store", reset=True)
            with (
                mock.patch.object(prov, "_start_mcp", return_value=mock.MagicMock()),
                mock.patch.object(prov, "_stop_mcp"),
                mock.patch.object(prov, "_send_claim_batch", side_effect=fake_send_batch),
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
                self.assertEqual(
                    [item["slot"] for item in captured_batches[0]],
                    ["d:0.amb_00000000", "d:1.amb_00000001"],
                )
                self.assertEqual(
                    [item["slot"] for item in captured_batches[1]],
                    ["d:2.amb_00000002", "d:3.amb_00000003"],
                )
                self.assertEqual(
                    [item["evidence"] for item in captured_batches[0]],
                    ["amb:0", "amb:1"],
                )
                self.assertEqual(
                    [item["evidence"] for item in captured_batches[1]],
                    ["amb:2", "amb:3"],
                )

                prov.prepare(Path(tmp) / "store2", reset=True)
                prov.ingest(
                    [AmbDocument(id="doc-e", content="Reset document.", user_id="u1")]
                )
                self.assertEqual(
                    [item["slot"] for item in captured_batches[2]],
                    ["d:0.amb_00000000"],
                )

    def test_max_shards_and_start_failure_cleanup(self) -> None:
        """NormaUdsAmbProvider rejects invalid max_shards and cleans up on MCP startup failure."""
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            prov = NormaUdsAmbProvider(norma_bin=fake_bin, max_shards=1)
            self.assertEqual(prov._max_shards, 1)
            for bad in (0, -1, 2, 4, True):
                with self.assertRaises(ValueError):
                    NormaUdsAmbProvider(norma_bin=fake_bin, max_shards=bad)

            store_dir = Path(tmp) / "store"
            prov.prepare(store_dir, reset=True)
            with mock.patch.object(
                prov,
                "build_mcp_command",
                return_value=["/nonexistent-norma-v2-binary-for-test"],
            ):
                with self.assertRaises(OSError):
                    prov._start_mcp()
            self.assertFalse((store_dir / "serve.stderr.log").exists())

    def test_live_norma_v2_providers_end_to_end(self) -> None:
        """End-to-end integration test against the real Norma v2 binary when available."""
        live_bin = _find_live_norma_bin()
        if live_bin is None:
            self.skipTest("live Norma v2 binary not built")

        with tempfile.TemporaryDirectory(prefix="norma-amb-live-") as tmp:
            tmp_path = Path(tmp)

            # 1. NormaMemoryProvider: mem_claim batch ingest + mem_project search
            with NormaMemoryProvider(
                NormaProviderConfig(
                    norma_bin=str(live_bin),
                    data_dir=tmp_path / "mem_store",
                    space_id="amb_live",
                    max_tokens=2048,
                    return_raw=False,
                    durability="bulk",
                )
            ) as provider:
                n = provider.add_documents(
                    [
                        Document(
                            doc_id="leica-1",
                            content="Bought a vintage Leica M3 rangefinder camera in Kyoto.",
                            timestamp="2023-03-25T10:15:00Z",
                            session_id="s1",
                            role="user",
                        ),
                        Document(
                            doc_id="lease-2",
                            content="Renewed the studio darkroom lease for twelve months.",
                            timestamp="2023-04-02",
                            session_id="s2",
                            role="user",
                        ),
                    ]
                )
                self.assertEqual(n, 2)
                res = provider.search("Leica M3 camera Kyoto", question_date="2023-05-25")
                self.assertIsNone(res.raw_response)
                self.assertGreaterEqual(len(res.documents), 1)
                self.assertEqual(res.documents[0].doc_id, "leica-1")
                self.assertTrue(
                    res.documents[0].content.startswith("[2023-03-25] Bought a vintage Leica")
                )

            # 2. NormaUdsAmbProvider: slice_document_exact + 32-item MCP batch + filtered/CLI retrieval
            amb_prov = NormaUdsAmbProvider(norma_bin=live_bin, recall_mode="mcp")
            amb_prov.prepare(tmp_path / "batch_store", reset=True)
            try:
                amb_prov.ingest(
                    [
                        AmbDocument(
                            id="legal-1",
                            content=(
                                "indemnification_clause Vendor AcmeCorp indemnifies buyer "
                                "for third-party patent claims up to two million dollars.\n\n"
                                "governing_law Agreement is governed by Delaware law."
                            ),
                            timestamp="2024-02-10",
                            user_id="tenant-a",
                        ),
                        AmbDocument(
                            id="hist-2",
                            content="database_engine AcmeCorp previously used MySQL 5.7 before migrating.",
                            timestamp="2022-01-15",
                            user_id="tenant-a",
                        ),
                    ]
                )
                self.assertGreaterEqual(amb_prov.last_ingest_profile["total_items"], 3)
                hits, raw = amb_prov.retrieve("Delaware governing law", k=3, user_id="tenant-a")
                self.assertIsNone(raw)
                self.assertGreaterEqual(len(hits), 1)
                self.assertEqual(hits[0].id, "legal-1")
                self.assertIn("Delaware law", hits[0].content)

                # Tag filter: exclude state:historical
                cur_only, _ = amb_prov.retrieve(
                    "AcmeCorp",
                    k=5,
                    user_id="tenant-a",
                    filters={"none": ["state:historical"]},
                )
                self.assertEqual([d.id for d in cur_only], ["legal-1"])
            finally:
                amb_prov.cleanup()

            # 3. CLI recall_mode against persisted store
            cli_prov = NormaUdsAmbProvider(norma_bin=live_bin, recall_mode="cli")
            cli_prov.prepare(tmp_path / "cli_store", reset=True)
            try:
                cli_prov.ingest(
                    [
                        AmbDocument(
                            id="doc-cli",
                            content="PostgreSQL logical replication uses pgoutput slot.",
                            user_id="u-cli",
                        )
                    ]
                )
                cli_hits, _ = cli_prov.retrieve("pgoutput logical replication", k=2, user_id="u-cli")
                self.assertEqual(len(cli_hits), 1)
                self.assertEqual(cli_hits[0].id, "doc-cli")
            finally:
                cli_prov.cleanup()

    def test_norm2_blob_line_fallback_mixed_with_facts(self) -> None:
        """Fallback full_text parser captures BLOB lines alongside Fact lines and preserves hit order."""
        fact_short = "c3:11111111"
        blob_short = "c3:22222222"
        blob_id = "b3:abcdef012345"
        payload = {
            "full_text": "\n".join(
                [
                    "=== NORM/2 prefix_hash=b3:0123456789abcdef ===",
                    "[ACTIVE_TRUTHS]",
                    f'[{fact_short} E2] session:s1:user.doc_f1 = "[2024-01-10] Short fact note."',
                    f'[{blob_short} E2 BLOB] session:s1:user.doc_b1 => @blob:{blob_id} "[2024-01-12] Long offloaded report hint."',
                    "[/ACTIVE_TRUTHS]",
                ]
            ),
            "hits": [
                {"id": f"{blob_short}0000", "slot": "session:s1:user.doc_b1", "score_milli": 5100},
                {"id": f"{fact_short}0000", "slot": "session:s1:user.doc_f1", "score_milli": 3200},
            ],
        }
        docs = _extract_documents_from_project_payload(payload)
        self.assertEqual([d.doc_id for d in docs], ["b1", "f1"])
        self.assertEqual(docs[0].content, "[2024-01-12] Long offloaded report hint.")
        self.assertEqual(docs[0].timestamp, "2024-01-12")
        self.assertEqual(docs[0].metadata.get("blob_id"), blob_id)
        self.assertAlmostEqual(docs[0].score, 5.1)
        self.assertEqual(docs[1].content, "[2024-01-10] Short fact note.")
        self.assertAlmostEqual(docs[1].score, 3.2)

        no_hits = _extract_documents_from_project_payload({"full_text": payload["full_text"]})
        self.assertEqual([d.doc_id for d in no_hits], ["f1", "b1"])

    def test_search_hydrates_long_fact_mixed_blob_rule_proc_retract_and_skips_inline(self) -> None:
        """Compact hits hydrate full >320B Fact, >16 KiB paginated Blob, Rule/Proc/Retract in hit order."""
        long_fact_val = "[2024-03-01] " + ("alpha_fact_token " * 30) + "TAIL_MARKER_FACT"
        self.assertGreater(len(long_fact_val.encode("utf-8")), 320)

        # >16 KiB multi-page UTF-8 blob (including multibyte chars across pages).
        big_blob_val = "[2024-03-02] " + ("blob_segment_测试_" * 1100) + "TAIL_MARKER_BLOB"
        big_blob_bytes = big_blob_val.encode("utf-8")
        self.assertGreater(len(big_blob_bytes), 20000)

        blob_id = "b3:" + "b" * 64
        cid_blob = "c3:" + "1" * 64
        cid_fact = "c3:" + "2" * 64
        cid_rule = "c3:" + "3" * 64
        cid_proc = "c3:" + "4" * 64
        cid_ret = "c3:" + "5" * 64

        claims = {
            cid_blob: {
                "id": cid_blob,
                "slot": "session:s1:user.doc_bigblob",
                "payload": {"blob": {"blob_id": blob_id, "hint": "[2024-03-02] truncated hint"}},
                "blobs": [blob_id],
            },
            cid_fact: {
                "id": cid_fact,
                "slot": "session:s1:user.doc_longfact",
                "payload": {"fact": {"value": long_fact_val, "value_type": "text", "cardinality": "single"}},
            },
            cid_rule: {
                "id": cid_rule,
                "slot": "session:s1:user.doc_rule",
                "payload": {"rule": {"forbid": True, "rule": "never use raw sql", "redirect": "use parameterized queries", "pin": False}},
            },
            cid_proc: {
                "id": cid_proc,
                "slot": "session:s1:user.doc_proc",
                "payload": {"procedure": {"triggers": ["deploy"], "steps": ["run tests", "tag release"], "expect": "green ci"}},
            },
            cid_ret: {
                "id": cid_ret,
                "slot": "session:s1:user.doc_ret",
                "payload": {"retract": {"reason": "deprecated endpoint"}},
            },
        }
        deref_calls: list[dict[str, object]] = []

        class FakeProc:
            def __init__(self) -> None:
                self.started = False

            def start(self) -> object:
                self.started = True
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return self.started

            def close(self) -> int:
                self.started = False
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {
                        "full_text": "=== NORM/2 ===",
                        "hits": [
                            {"id": cid_blob, "slot": "session:s1:user.doc_bigblob", "score_milli": 9500},
                            {"id": cid_fact, "slot": "session:s1:user.doc_longfact", "score_milli": 8400},
                            {"id": cid_rule, "slot": "session:s1:user.doc_rule", "score_milli": 7300},
                            {"id": cid_proc, "slot": "session:s1:user.doc_proc", "score_milli": 6200},
                            {"id": cid_ret, "slot": "session:s1:user.doc_ret", "score_milli": 5100},
                        ],
                    }
                if name == "mem_deref":
                    deref_calls.append(dict(arguments))
                    ids = arguments["ids"]
                    if ids == [blob_id]:
                        offset = int(arguments.get("byte_offset", 0))
                        limit = min(int(arguments.get("byte_limit", 16384)), 16384)
                        end = min(len(big_blob_bytes), offset + limit)
                        while end > offset and (end < len(big_blob_bytes)):
                            try:
                                big_blob_bytes[offset:end].decode("utf-8")
                                break
                            except UnicodeDecodeError:
                                end -= 1
                        chunk = big_blob_bytes[offset:end]
                        return {
                            "claims": [],
                            "blobs": [
                                {
                                    "meta": {"blob_id": blob_id, "kind": "text", "byte_len": len(big_blob_bytes), "est_tokens": 7000, "hint": "", "created_ms": 0},
                                    "byte_offset": offset,
                                    "byte_len": len(chunk),
                                    "total_bytes": len(big_blob_bytes),
                                    "truncated": end < len(big_blob_bytes),
                                    "text_utf8": chunk.decode("utf-8"),
                                }
                            ],
                            "not_found": [],
                            "truncated": end < len(big_blob_bytes),
                        }
                    return {
                        "claims": [claims[i] for i in ids if i in claims],
                        "blobs": [],
                        "not_found": [],
                        "truncated": False,
                    }
                raise AssertionError(f"unexpected tool {name}")

        with tempfile.TemporaryDirectory(prefix="norma-amb-hyd-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=16384, return_raw=False),
                process_factory=lambda _cmd, _wd, _to: FakeProc(),  # type: ignore[arg-type,return-value]
            )
            try:
                res = prov.search("query")
            finally:
                prov.close()

        self.assertIsNone(res.raw_response)
        self.assertNotIn("truncated", res.metadata)
        self.assertEqual(
            [d.doc_id for d in res.documents],
            ["bigblob", "longfact", "rule", "proc", "ret"],
        )
        self.assertEqual(res.documents[0].content, big_blob_val)
        self.assertIn("TAIL_MARKER_BLOB", res.documents[0].content)
        self.assertAlmostEqual(res.documents[0].score, 9.5)
        self.assertEqual(res.documents[1].content, long_fact_val)
        self.assertIn("TAIL_MARKER_FACT", res.documents[1].content)
        self.assertAlmostEqual(res.documents[1].score, 8.4)
        self.assertIn("never use raw sql => USE use parameterized queries", res.documents[2].content)
        self.assertIn("do: run tests; tag release | expect: green ci", res.documents[3].content)
        self.assertIn("RETRACT: deprecated endpoint", res.documents[4].content)
        # 1 batched claim deref + >= 2 paginated blob derefs
        self.assertEqual(deref_calls[0]["space"], "amb")
        self.assertEqual(len(deref_calls[0]["ids"]), 5)
        blob_pages = [c for c in deref_calls if c["ids"] == [blob_id]]
        self.assertGreaterEqual(len(blob_pages), 2)
        self.assertEqual(blob_pages[0]["byte_offset"], 0)
        self.assertGreater(int(blob_pages[1]["byte_offset"]), 0)

    def test_search_deref_splits_truncated_batches_and_propagates_truncated(self) -> None:
        """mem_deref splits truncated claim batches down to 1 and sets metadata['truncated']."""
        ids = [f"c3:{i:064x}" for i in range(18)]
        deref_sizes: list[int] = []

        class SplitFakeProc:
            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return True

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {
                        "full_text": "",
                        "hits": [
                            {"id": cid, "slot": f"session:s:user.doc_{idx}", "score_milli": 1000 - idx}
                            for idx, cid in enumerate(ids)
                        ],
                    }
                if name == "mem_deref":
                    req_ids = list(arguments["ids"])
                    deref_sizes.append(len(req_ids))
                    # Simulate wire cap allowing at most 4 claims per deref response.
                    if len(req_ids) > 4:
                        kept = req_ids[:4]
                        return {
                            "claims": [
                                {"id": c, "slot": f"session:s:user.doc_{ids.index(c)}", "payload": {"fact": {"value": f"val-{ids.index(c)}"}}}
                                for c in kept
                            ],
                            "not_found": [],
                            "truncated": True,
                        }
                    return {
                        "claims": [
                            {"id": c, "slot": f"session:s:user.doc_{ids.index(c)}", "payload": {"fact": {"value": f"val-{ids.index(c)}"}}}
                            for c in req_ids
                        ],
                        "not_found": [],
                        "truncated": False,
                    }
                raise AssertionError(name)

        with tempfile.TemporaryDirectory(prefix="norma-amb-split-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=4096),
                process_factory=lambda _cmd, _wd, _to: SplitFakeProc(),  # type: ignore[arg-type,return-value]
            )
            try:
                res = prov.search("q")
            finally:
                prov.close()

        self.assertEqual(deref_sizes[0], 16)
        self.assertEqual(len(res.documents), 18)
        self.assertEqual([d.doc_id for d in res.documents], [str(i) for i in range(18)])
        self.assertNotIn("truncated", res.metadata)

        # Now verify mem_project truncated=True and missing text_utf8 propagate metadata['truncated'].
        blob_id = "b3:" + "a" * 64
        cid_b = "c3:" + "9" * 64

        class TruncFakeProc:
            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return True

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {
                        "full_text": "",
                        "truncated": False,
                        "hits": [{"id": cid_b, "slot": "session:s:user.doc_b", "score_milli": 1000}],
                    }
                if arguments["ids"] == [cid_b]:
                    return {
                        "claims": [{"id": cid_b, "slot": "session:s:user.doc_b", "payload": {"blob": {"blob_id": blob_id, "hint": "binary hint"}}}],
                        "not_found": [],
                        "truncated": False,
                    }
                return {
                    "blobs": [{"meta": {"blob_id": blob_id}, "byte_offset": 0, "byte_len": 10, "total_bytes": 100, "truncated": True}],
                    "not_found": [],
                    "truncated": True,
                }

        with tempfile.TemporaryDirectory(prefix="norma-amb-trunc-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=4096),
                process_factory=lambda _cmd, _wd, _to: TruncFakeProc(),  # type: ignore[arg-type,return-value]
            )
            try:
                res = prov.search("q")
            finally:
                prov.close()

        self.assertTrue(res.metadata.get("truncated"))
        self.assertEqual(len(res.documents), 1)
        self.assertEqual(res.documents[0].content, "binary hint")

        class ProjectTruncProc:
            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return True

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                return {
                    "truncated": True,
                    "hits": [{"id": "h1", "content": "inline hit", "score": 0.9}],
                }

        with tempfile.TemporaryDirectory(prefix="norma-amb-ptrunc-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=4096),
                process_factory=lambda _cmd, _wd, _to: ProjectTruncProc(),  # type: ignore[arg-type,return-value]
            )
            try:
                res = prov.search("q")
            finally:
                prov.close()

        self.assertTrue(res.metadata.get("truncated"))
        self.assertEqual([d.content for d in res.documents], ["inline hit"])

    def test_mcp_proc_null_id_error_fast_fail_and_bool_id_excluded(self) -> None:
        """rpc() and rpc_batch() fail immediately on id:null errors and never match bool IDs."""
        null_err_server = textwrap.dedent(
            """\
            import json, sys
            for raw in sys.stdin:
                line = raw.strip()
                if not line:
                    continue
                parsed = json.loads(line)
                if isinstance(parsed, list):
                    # First send a bool-id spoof for id=1, then null-id error.
                    sys.stdout.write(json.dumps([{"jsonrpc": "2.0", "id": True, "result": {"spoof": 1}}]) + "\\n")
                    sys.stdout.flush()
                    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}}) + "\\n")
                    sys.stdout.flush()
                else:
                    mode = (parsed.get("params") or {}).get("mode", "null_err")
                    if mode == "bool_then_real":
                        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": True, "result": {"spoof": True}}) + "\\n")
                        sys.stdout.flush()
                        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": parsed["id"], "result": {"real": True}}) + "\\n")
                        sys.stdout.flush()
                    else:
                        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "invalid request"}}) + "\\n")
                        sys.stdout.flush()
            """
        )
        with tempfile.TemporaryDirectory(prefix="norma-amb-nullid-") as tmp:
            work_dir = Path(tmp)
            script = work_dir / "srv.py"
            script.write_text(null_err_server, encoding="utf-8")
            proc = NormaMcpProcess(
                [sys.executable, "-u", str(script)],
                work_dir=work_dir,
                timeout_s=5.0,
            )
            try:
                proc.start()
                self.assertTrue(proc.is_alive())

                # bool id=true must NOT match req_id=1.
                ok_resp = proc.rpc("ping", {"mode": "bool_then_real"})
                self.assertEqual(ok_resp["result"], {"real": True})

                t0 = time.monotonic()
                with self.assertRaises(NormaProcessError) as ctx1:
                    proc.rpc("ping", {"mode": "null_err"})
                self.assertLess(time.monotonic() - t0, 1.0)
                self.assertIn("invalid request", str(ctx1.exception))

                t1 = time.monotonic()
                with self.assertRaises(NormaProcessError) as ctx2:
                    proc.rpc_batch([("ping", {}), ("ping", {})])
                self.assertLess(time.monotonic() - t1, 1.0)
                self.assertIn("parse error", str(ctx2.exception))
            finally:
                proc.close()
            self.assertFalse(proc.is_alive())

    def test_subprocess_crash_reconnect_and_app_error_preserves_live_proc(self) -> None:
        """EOF/dead child resets and reconnects on both providers; live isError/-32022 keeps proc."""
        procs: list[object] = []

        class ControllableProc:
            def __init__(self, idx: int) -> None:
                self.idx = idx
                self.alive = False
                self.closed = False
                self.next_exc: NormaProcessError | None = None
                self.kill_on_next = False

            def start(self) -> object:
                self.alive = True
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return self.alive and not self.closed

            def close(self) -> int:
                self.alive = False
                self.closed = True
                return 0

            def call_tools_batch(self, calls: object, **_kw: object) -> list[dict[str, object]]:
                if self.next_exc is not None:
                    exc = self.next_exc
                    self.next_exc = None
                    if self.kill_on_next:
                        self.alive = False
                        self.kill_on_next = False
                    raise exc
                return [{} for _ in calls]  # type: ignore[union-attr]

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if self.next_exc is not None:
                    exc = self.next_exc
                    self.next_exc = None
                    if self.kill_on_next:
                        self.alive = False
                        self.kill_on_next = False
                    raise exc
                return {"documents": [{"doc_id": f"p{self.idx}", "content": "ok"}]}

        def factory(_cmd: object, _wd: object, _to: object) -> ControllableProc:
            p = ControllableProc(len(procs))
            procs.append(p)
            return p

        # 1. NormaMemoryProvider
        with tempfile.TemporaryDirectory(prefix="norma-amb-rec-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp)),
                process_factory=factory,  # type: ignore[arg-type]
            )
            try:
                r0 = prov.search("q")
                self.assertEqual(r0.documents[0].doc_id, "p0")

                # Application-level error (-32022) on alive proc must NOT reset it.
                procs[0].next_exc = NormaProcessError("mcp rpc error for mem_claim: {'code': -32022}")  # type: ignore[attr-defined]
                with self.assertRaises(NormaProcessError):
                    prov.add_documents([Document(doc_id="x", content="secret")])
                self.assertFalse(procs[0].closed)  # type: ignore[attr-defined]

                # EOF transport error resets proc and next search spawns p1.
                procs[0].next_exc = NormaProcessError("mcp eof waiting for mem_project (id=2)")  # type: ignore[attr-defined]
                with self.assertRaises(NormaProcessError):
                    prov.search("q")
                self.assertTrue(procs[0].closed)  # type: ignore[attr-defined]

                r1 = prov.search("q")
                self.assertEqual(r1.documents[0].doc_id, "p1")

                # Dead child detected by _ensure_started() spawns p2.
                procs[1].alive = False  # type: ignore[attr-defined]
                r2 = prov.search("q")
                self.assertEqual(r2.documents[0].doc_id, "p2")
            finally:
                prov.close()

        # 2. NormaUdsAmbProvider
        uds_procs: list[ControllableProc] = []

        def make_uds_proc(*_args: object, **_kwargs: object) -> ControllableProc:
            p = ControllableProc(len(uds_procs))
            uds_procs.append(p)
            return p

        with tempfile.TemporaryDirectory(prefix="norma-amb-udsrec-") as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            amb = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="mcp")
            amb.prepare(Path(tmp) / "store", reset=True)
            with mock.patch.object(norma_uds_amb, "NormaMcpProcess", side_effect=make_uds_proc):
                p0 = amb._start_mcp()
                uds_procs[0].next_exc = NormaProcessError("mcp tool mem_claim returned isError: bad")
                with self.assertRaises(NormaProcessError):
                    amb._send_claim_batch(p0, [{"space": "s", "slot": "d:0.amb_00000000", "value": "v"}])
                self.assertFalse(uds_procs[0].closed)

                uds_procs[0].next_exc = NormaProcessError("mcp eof waiting for batch")
                with self.assertRaises(NormaProcessError):
                    amb._send_claim_batch(p0, [{"space": "s", "slot": "d:0.amb_00000000", "value": "v"}])
                self.assertTrue(uds_procs[0].closed)

                p1 = amb._start_mcp()
                self.assertIs(p1, uds_procs[1])
                uds_procs[1].alive = False
                p2 = amb._start_mcp()
                self.assertIs(p2, uds_procs[2])
                self.assertTrue(uds_procs[1].closed)
                amb.cleanup()

    def test_uds_retrieve_limit_256_max_tokens_and_cli_fallback_on_truncated(self) -> None:
        """NormaUdsAmbProvider uses max_tokens=64 when not return_raw and falls back to CLI on truncated."""
        mcp_calls: list[dict[str, object]] = []

        class FakeUdsProc:
            def __init__(self, truncated: bool) -> None:
                self._truncated = truncated

            def is_alive(self) -> bool:
                return True

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                mcp_calls.append({"name": name, "arguments": dict(arguments)})
                return {
                    "truncated": self._truncated,
                    "hits": [
                        {"id": "c3:1111", "slot": "d:0.amb_00000000", "score_milli": 1000}
                    ],
                }

        with tempfile.TemporaryDirectory(prefix="norma-amb-uds256-") as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)

            amb = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="mcp", return_raw=False)
            amb.prepare(Path(tmp) / "store", reset=True)
            amb._space_tag_vocab["amb_default"] = {"state:current"}
            atom_id = amb._atom_to_slice.append("amb_default\x00d0", 0)
            amb._docs["amb_default\x00d0"] = {
                "id": "d0",
                "user_id": None,
                "space_id": "amb_default",
                "content": "alpha body",
                "timestamp": None,
                "tags": {"state:current"},
            }
            amb._doc_chunks["amb_default\x00d0"] = [(0, 10)]

            # 1. Non-truncated: passes max_tokens=64 when not return_raw, no CLI fallback.
            with (
                mock.patch.object(amb, "_start_mcp", return_value=FakeUdsProc(truncated=False)),
                mock.patch.object(amb, "_call_norma_project_cli") as cli_mock,
            ):
                resp = amb._call_norma_project(space_id="amb_default", query="alpha", limit=256)
            self.assertFalse(resp["truncated"])
            self.assertEqual(mcp_calls[-1]["arguments"]["limit"], 256)
            self.assertEqual(mcp_calls[-1]["arguments"]["max_tokens"], 64)
            cli_mock.assert_not_called()

            # 2. Truncated: falls back to _call_norma_project_cli preserving limit=256.
            cli_resp = {"hits": [{"id": "c3:2222", "slot": f"d:0.{atom_id}", "score_milli": 900}]}
            with (
                mock.patch.object(amb, "_start_mcp", return_value=FakeUdsProc(truncated=True)),
                mock.patch.object(amb, "_call_norma_project_cli", return_value=cli_resp) as cli_mock,
            ):
                docs, raw = amb.retrieve("alpha", k=64)
            self.assertIsNone(raw)
            cli_mock.assert_called_once_with(space_id="amb_default", query="alpha", limit=256)
            self.assertEqual([d.id for d in docs], ["d0"])

            # 3. return_raw=True uses max_tokens=4096.
            amb_raw = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="mcp", return_raw=True)
            amb_raw.prepare(Path(tmp) / "store_raw", reset=True)
            with mock.patch.object(amb_raw, "_start_mcp", return_value=FakeUdsProc(truncated=False)):
                amb_raw._call_norma_project(space_id="amb_default", query="alpha", limit=256)
            self.assertEqual(mcp_calls[-1]["arguments"]["max_tokens"], 4096)

    def test_concurrent_stale_proc_error_preserves_healthy_replacement(self) -> None:
        """A late transport error on stale proc0 does not close newly spawned healthy proc1."""
        # 1. NormaMemoryProvider (search + add_documents)
        mem_procs: list[object] = []
        entered_call = threading.Event()
        release_call = threading.Event()

        class StaleRaceProc:
            def __init__(self, idx: int) -> None:
                self.idx = idx
                self.alive = False
                self.closed = False

            def start(self) -> object:
                self.alive = True
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return self.alive and not self.closed

            def close(self) -> int:
                self.alive = False
                self.closed = True
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                del name, arguments
                if self.idx == 0:
                    entered_call.set()
                    release_call.wait(timeout=5.0)
                    raise NormaProcessError("mcp eof waiting for mem_project (id=2)")
                return {"documents": [{"doc_id": f"p{self.idx}", "content": "healthy"}]}

            def call_tools_batch(self, calls: object, **_kw: object) -> list[dict[str, object]]:
                if self.idx == 0:
                    raise NormaProcessError("mcp eof waiting for batch")
                return [{} for _ in calls]  # type: ignore[union-attr]

        def mem_factory(_cmd: object, _wd: object, _to: object) -> StaleRaceProc:
            p = StaleRaceProc(len(mem_procs))
            mem_procs.append(p)
            return p

        with tempfile.TemporaryDirectory(prefix="norma-amb-race-mem-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp)),
                process_factory=mem_factory,  # type: ignore[arg-type]
            )
            try:
                p0 = prov._ensure_started()
                self.assertIs(p0, mem_procs[0])

                stale_errors: list[BaseException] = []

                def stale_search() -> None:
                    try:
                        prov.search("stale")
                    except BaseException as exc:  # noqa: BLE001
                        stale_errors.append(exc)

                t = threading.Thread(target=stale_search)
                t.start()
                self.assertTrue(entered_call.wait(timeout=5.0))

                # Mark proc0 dead so another caller spawns healthy proc1.
                mem_procs[0].alive = False  # type: ignore[attr-defined]
                res1 = prov.search("fresh")
                self.assertEqual(res1.documents[0].doc_id, "p1")
                self.assertEqual(len(mem_procs), 2)
                self.assertFalse(mem_procs[1].closed)  # type: ignore[attr-defined]

                # Release stale proc0 transport error; it must NOT close proc1.
                release_call.set()
                t.join(timeout=5.0)
                self.assertFalse(t.is_alive())
                self.assertEqual(len(stale_errors), 1)
                self.assertIsInstance(stale_errors[0], NormaProcessError)
                self.assertFalse(mem_procs[1].closed)  # type: ignore[attr-defined]
                self.assertIs(prov._proc, mem_procs[1])

                # Subsequent search still reuses healthy proc1 (no proc2 spawned).
                res2 = prov.search("after")
                self.assertEqual(res2.documents[0].doc_id, "p1")
                self.assertEqual(len(mem_procs), 2)
            finally:
                prov.close()

        # 2. NormaUdsAmbProvider (_call_norma_project + _send_claim_batch)
        uds_procs: list[StaleRaceProc] = []
        entered_call.clear()
        release_call.clear()

        def make_uds_proc(*_args: object, **_kwargs: object) -> StaleRaceProc:
            p = StaleRaceProc(len(uds_procs))
            uds_procs.append(p)
            return p

        with tempfile.TemporaryDirectory(prefix="norma-amb-race-uds-") as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            amb = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="mcp")
            amb.prepare(Path(tmp) / "store", reset=True)
            try:
                with mock.patch.object(norma_uds_amb, "NormaMcpProcess", side_effect=make_uds_proc):
                    p0 = amb._start_mcp()
                    self.assertIs(p0, uds_procs[0])

                    uds_errors: list[BaseException] = []

                    def stale_project() -> None:
                        try:
                            amb._call_norma_project(space_id="s", query="q", limit=8)
                        except BaseException as exc:  # noqa: BLE001
                            uds_errors.append(exc)

                    t = threading.Thread(target=stale_project)
                    t.start()
                    self.assertTrue(entered_call.wait(timeout=5.0))

                    # proc0 dies; another caller spawns healthy proc1.
                    uds_procs[0].alive = False
                    p1 = amb._start_mcp()
                    self.assertIs(p1, uds_procs[1])
                    self.assertFalse(uds_procs[1].closed)

                    # Release stale proc0 transport error; proc1 must survive.
                    release_call.set()
                    t.join(timeout=5.0)
                    self.assertFalse(t.is_alive())
                    self.assertEqual(len(uds_errors), 1)
                    self.assertIsInstance(uds_errors[0], NormaProcessError)
                    self.assertFalse(uds_procs[1].closed)
                    self.assertIs(amb._mcp_proc, uds_procs[1])

                    # Stale proc0 batch transport error also must NOT kill healthy proc1.
                    with self.assertRaises(NormaProcessError):
                        amb._send_claim_batch(
                            p0,
                            [{"space": "s", "slot": "d:0.amb_00000000", "value": "v"}],
                        )
                    self.assertFalse(uds_procs[1].closed)
                    self.assertIs(amb._mcp_proc, uds_procs[1])
            finally:
                amb.cleanup()

    def test_deref_mixed_truncation_refetches_oversized_single_claim_only(self) -> None:
        """Single returned claim >= 14_000B under truncated=True re-fetches alone; < 14_000B does not."""
        cid_big = "c3:" + "a" * 64
        cid_small = "c3:" + "b" * 64
        big_claim = {
            "id": cid_big,
            "slot": "session:s:user.doc_big",
            "payload": {"fact": {"value": "X" * 14500}},
        }
        small_claim = {
            "id": cid_small,
            "slot": "session:s:user.doc_small",
            "payload": {"fact": {"value": "short note"}},
        }
        self.assertGreaterEqual(
            len(json.dumps(big_claim, ensure_ascii=False, separators=(",", ":")).encode("utf-8")),
            14_000,
        )
        self.assertLess(
            len(json.dumps(small_claim, ensure_ascii=False, separators=(",", ":")).encode("utf-8")),
            14_000,
        )

        # (b) Oversized single returned claim (>= 14_000 bytes) triggers [cid_big] re-fetch and propagates truncated=True.
        big_deref_calls: list[list[str]] = []

        class OversizedTruncProc:
            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return True

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {
                        "full_text": "",
                        "hits": [
                            {"id": cid_big, "slot": "session:s:user.doc_big", "score_milli": 9000},
                            {"id": cid_small, "slot": "session:s:user.doc_small", "score_milli": 5000},
                        ],
                    }
                if name == "mem_deref":
                    req_ids = list(arguments["ids"])
                    big_deref_calls.append(req_ids)
                    if req_ids == [cid_big, cid_small]:
                        return {"claims": [big_claim], "not_found": [], "truncated": True}
                    if req_ids == [cid_big]:
                        return {"claims": [big_claim], "not_found": [], "truncated": True}
                    if req_ids == [cid_small]:
                        return {"claims": [small_claim], "not_found": [], "truncated": False}
                raise AssertionError(f"unexpected call {name} {arguments}")

        with tempfile.TemporaryDirectory(prefix="norma-amb-bigtrunc-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=16384),
                process_factory=lambda _cmd, _wd, _to: OversizedTruncProc(),  # type: ignore[arg-type,return-value]
            )
            try:
                res_big = prov.search("q")
            finally:
                prov.close()

        self.assertEqual(big_deref_calls, [[cid_big, cid_small], [cid_big], [cid_small]])
        self.assertTrue(res_big.metadata.get("truncated"))
        self.assertEqual([d.doc_id for d in res_big.documents], ["big", "small"])

        # (c) Non-shrunk single returned claim (< 14_000 bytes) does NOT re-fetch itself.
        cid_ok = "c3:" + "c" * 64
        cid_other = "c3:" + "d" * 64
        ok_claim = {
            "id": cid_ok,
            "slot": "session:s:user.doc_ok",
            "payload": {"fact": {"value": "normal compact claim"}},
        }
        other_claim = {
            "id": cid_other,
            "slot": "session:s:user.doc_other",
            "payload": {"fact": {"value": "second compact claim"}},
        }
        small_deref_calls: list[list[str]] = []

        class SmallTruncProc:
            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return True

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {
                        "full_text": "",
                        "hits": [
                            {"id": cid_ok, "slot": "session:s:user.doc_ok", "score_milli": 9000},
                            {"id": cid_other, "slot": "session:s:user.doc_other", "score_milli": 5000},
                        ],
                    }
                if name == "mem_deref":
                    req_ids = list(arguments["ids"])
                    small_deref_calls.append(req_ids)
                    if req_ids == [cid_ok, cid_other]:
                        return {"claims": [ok_claim], "not_found": [], "truncated": True}
                    if req_ids == [cid_other]:
                        return {"claims": [other_claim], "not_found": [], "truncated": False}
                raise AssertionError(f"unexpected call {name} {arguments}")

        with tempfile.TemporaryDirectory(prefix="norma-amb-smalltrunc-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=4096),
                process_factory=lambda _cmd, _wd, _to: SmallTruncProc(),  # type: ignore[arg-type,return-value]
            )
            try:
                res_small = prov.search("q")
            finally:
                prov.close()

        self.assertEqual(small_deref_calls, [[cid_ok, cid_other], [cid_other]])
        self.assertNotIn("truncated", res_small.metadata)
        self.assertEqual([d.doc_id for d in res_small.documents], ["ok", "other"])

    def test_invalid_json_line_resets_without_retrying_mem_claim(self) -> None:
        """'mcp invalid json line' resets transport on both providers without retrying mem_claim."""
        mem_procs: list[object] = []

        class InvalidJsonProc:
            def __init__(self, idx: int) -> None:
                self.idx = idx
                self.alive = False
                self.closed = False
                self.batch_calls = 0

            def start(self) -> object:
                self.alive = True
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return self.alive and not self.closed

            def close(self) -> int:
                self.alive = False
                self.closed = True
                return 0

            def call_tools_batch(self, calls: object, **_kw: object) -> list[dict[str, object]]:
                self.batch_calls += 1
                if self.idx == 0:
                    raise NormaProcessError("mcp invalid json line while reading response")
                return [{} for _ in calls]  # type: ignore[union-attr]

        def mem_factory(_cmd: object, _wd: object, _to: object) -> InvalidJsonProc:
            p = InvalidJsonProc(len(mem_procs))
            mem_procs.append(p)
            return p

        with tempfile.TemporaryDirectory(prefix="norma-amb-invjson-mem-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp)),
                process_factory=mem_factory,  # type: ignore[arg-type]
            )
            try:
                with self.assertRaises(NormaProcessError):
                    prov.add_documents([Document(doc_id="d1", content="hello")])
                self.assertEqual(mem_procs[0].batch_calls, 1)  # type: ignore[attr-defined]
                self.assertTrue(mem_procs[0].closed)  # type: ignore[attr-defined]
                self.assertIsNone(prov._proc)

                # Subsequent write spawns a fresh proc1.
                self.assertEqual(prov.add_documents([Document(doc_id="d2", content="world")]), 1)
                self.assertEqual(len(mem_procs), 2)
                self.assertEqual(mem_procs[1].batch_calls, 1)  # type: ignore[attr-defined]
            finally:
                prov.close()

        uds_procs: list[InvalidJsonProc] = []

        def make_uds_proc(*_args: object, **_kwargs: object) -> InvalidJsonProc:
            p = InvalidJsonProc(len(uds_procs))
            uds_procs.append(p)
            return p

        with tempfile.TemporaryDirectory(prefix="norma-amb-invjson-uds-") as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            amb = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="mcp")
            amb.prepare(Path(tmp) / "store", reset=True)
            try:
                with mock.patch.object(norma_uds_amb, "NormaMcpProcess", side_effect=make_uds_proc):
                    p0 = amb._start_mcp()
                    with self.assertRaises(NormaProcessError):
                        amb._send_claim_batch(
                            p0,
                            [{"space": "s", "slot": "d:0.amb_00000000", "value": "v"}],
                        )
                    self.assertEqual(uds_procs[0].batch_calls, 1)
                    self.assertTrue(uds_procs[0].closed)
                    self.assertIsNone(amb._mcp_proc)

                    p1 = amb._start_mcp()
                    self.assertIs(p1, uds_procs[1])
            finally:
                amb.cleanup()

    def test_close_never_called_while_proc_or_mcp_lock_is_held(self) -> None:
        """All close() calls in _ensure_started/_reset_proc/_start_mcp/_stop_mcp run outside locks."""
        close_events: list[tuple[str, bool]] = []

        class LockCheckProc:
            def __init__(self, label: str, lock: threading.Lock, fail_init: bool = False) -> None:
                self.label = label
                self.lock = lock
                self.fail_init = fail_init
                self.alive = False
                self.closed = False

            def start(self) -> object:
                self.alive = True
                return self

            def initialize(self) -> dict[str, object]:
                if self.fail_init:
                    raise NormaProcessError("init failed")
                return {}

            def is_alive(self) -> bool:
                return self.alive and not self.closed

            def close(self) -> int:
                acquired = self.lock.acquire(blocking=False)
                if acquired:
                    self.lock.release()
                close_events.append((self.label, acquired))
                self.alive = False
                self.closed = True
                return 0

        # 1. NormaMemoryProvider: dead replace, failed new init, failed re-init, _reset_proc
        with tempfile.TemporaryDirectory(prefix="norma-amb-lock-mem-") as tmp:
            prov_holder: list[NormaMemoryProvider] = []
            seq_idx = [0]

            def mem_factory(_cmd: object, _wd: object, _to: object) -> LockCheckProc:
                idx = seq_idx[0]
                seq_idx[0] += 1
                # idx=0 healthy, idx=1 fails init, idx=2 healthy
                return LockCheckProc(f"mem-{idx}", prov_holder[0]._proc_lock, fail_init=(idx == 1))

            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp)),
                process_factory=mem_factory,  # type: ignore[arg-type]
            )
            prov_holder.append(prov)
            try:
                p0 = prov._ensure_started()
                # Mark p0 dead; next _ensure_started spawns p1 which fails initialize():
                # both p0 and p1 must be closed OUTSIDE _proc_lock.
                p0.alive = False  # type: ignore[attr-defined]
                with self.assertRaises(NormaProcessError):
                    prov._ensure_started()

                # Next _ensure_started spawns healthy p2; then simulate uninitialized p2 failing init.
                p2 = prov._ensure_started()
                p2.fail_init = True  # type: ignore[attr-defined]
                prov._initialized = False
                with self.assertRaises(NormaProcessError):
                    prov._ensure_started()
            finally:
                prov.close()

        self.assertEqual(
            close_events,
            [("mem-0", True), ("mem-1", True), ("mem-2", True)],
        )

        # 2. NormaUdsAmbProvider: dead replace, failed init, _stop_mcp
        close_events.clear()
        with tempfile.TemporaryDirectory(prefix="norma-amb-lock-uds-") as tmp:
            fake_bin = Path(tmp) / "norma"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_bin.chmod(0o755)
            amb = NormaUdsAmbProvider(norma_bin=fake_bin, recall_mode="mcp")
            amb.prepare(Path(tmp) / "store", reset=True)
            uds_idx = [0]

            def make_uds_proc(*_args: object, **_kwargs: object) -> LockCheckProc:
                idx = uds_idx[0]
                uds_idx[0] += 1
                return LockCheckProc(f"uds-{idx}", amb._mcp_lock, fail_init=(idx == 1))

            try:
                with mock.patch.object(norma_uds_amb, "NormaMcpProcess", side_effect=make_uds_proc):
                    p0 = amb._start_mcp()
                    p0.alive = False  # type: ignore[attr-defined]
                    with self.assertRaises(NormaProcessError):
                        amb._start_mcp()
                    amb._start_mcp()
                    amb._stop_mcp()
            finally:
                amb.cleanup()

        self.assertEqual(
            close_events,
            [("uds-0", True), ("uds-1", True), ("uds-2", True)],
        )

    def test_deref_trimmed_non_fact_claim_under_14k_refetches_and_preserves_missing(self) -> None:
        """Trimmed non-Fact (<14_000B) in a truncated multi-ID batch re-fetches alone without skipping missing."""
        cid_proc = "c3:" + "e" * 64
        cid_other = "c3:" + "f" * 64
        # Simulates encode_deref_mcp popping a large 2nd step from a Procedure: expect="" and < 14_000B.
        trimmed_proc_claim = {
            "id": cid_proc,
            "slot": "session:s:user.doc_proc",
            "payload": {"procedure": {"triggers": [], "steps": ["step 1 only"], "expect": ""}},
        }
        other_claim = {
            "id": cid_other,
            "slot": "session:s:user.doc_other",
            "payload": {"fact": {"value": "second doc value"}},
        }
        self.assertLess(
            len(json.dumps(trimmed_proc_claim, ensure_ascii=False, separators=(",", ":")).encode("utf-8")),
            14_000,
        )

        deref_calls: list[list[str]] = []

        class TrimmedProcFake:
            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return True

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {
                        "full_text": "",
                        "hits": [
                            {"id": cid_proc, "slot": "session:s:user.doc_proc", "score_milli": 9000},
                            {"id": cid_other, "slot": "session:s:user.doc_other", "score_milli": 5000},
                        ],
                    }
                if name == "mem_deref":
                    req_ids = list(arguments["ids"])
                    deref_calls.append(req_ids)
                    if req_ids == [cid_proc, cid_other]:
                        return {"claims": [trimmed_proc_claim], "not_found": [], "truncated": True}
                    if req_ids == [cid_proc]:
                        return {"claims": [trimmed_proc_claim], "not_found": [], "truncated": True}
                    if req_ids == [cid_other]:
                        return {"claims": [other_claim], "not_found": [], "truncated": False}
                raise AssertionError(f"unexpected call {name} {arguments}")

        with tempfile.TemporaryDirectory(prefix="norma-amb-trimproc-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=4096),
                process_factory=lambda _cmd, _wd, _to: TrimmedProcFake(),  # type: ignore[arg-type,return-value]
            )
            try:
                res = prov.search("q")
            finally:
                prov.close()

        self.assertEqual(deref_calls, [[cid_proc, cid_other], [cid_proc], [cid_other]])
        self.assertTrue(res.metadata.get("truncated"))
        self.assertEqual([d.doc_id for d in res.documents], ["proc", "other"])
        self.assertIn("do: step 1 only", res.documents[0].content)
        self.assertEqual(res.documents[1].content, "second doc value")

        # Also test trimmed Rule (< 14_000B with ...[truncated]) when the 2nd ID is in not_found (missing empty).
        cid_rule = "c3:" + "7" * 64
        cid_nf = "c3:" + "8" * 64
        trimmed_rule_claim = {
            "id": cid_rule,
            "slot": "session:s:user.doc_rule",
            "payload": {"rule": {"forbid": True, "rule": "full rule...[truncated]", "redirect": "use safe api", "pin": False}},
        }
        rule_deref_calls: list[list[str]] = []

        class TrimmedRuleFake:
            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return True

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {
                        "full_text": "",
                        "hits": [
                            {"id": cid_rule, "slot": "session:s:user.doc_rule", "score_milli": 8000},
                            {"id": cid_nf, "slot": "session:s:user.doc_nf", "score_milli": 4000},
                        ],
                    }
                if name == "mem_deref":
                    req_ids = list(arguments["ids"])
                    rule_deref_calls.append(req_ids)
                    if req_ids == [cid_rule, cid_nf]:
                        return {"claims": [trimmed_rule_claim], "not_found": [cid_nf], "truncated": True}
                    if req_ids == [cid_rule]:
                        return {
                            "claims": [
                                {
                                    "id": cid_rule,
                                    "slot": "session:s:user.doc_rule",
                                    "payload": {"rule": {"forbid": True, "rule": "full rule text", "redirect": "use safe api", "pin": False}},
                                }
                            ],
                            "not_found": [],
                            "truncated": False,
                        }
                raise AssertionError(f"unexpected call {name} {arguments}")

        with tempfile.TemporaryDirectory(prefix="norma-amb-trimrule-") as tmp:
            prov = NormaMemoryProvider(
                NormaProviderConfig(data_dir=Path(tmp), max_tokens=4096),
                process_factory=lambda _cmd, _wd, _to: TrimmedRuleFake(),  # type: ignore[arg-type,return-value]
            )
            try:
                res_rule = prov.search("q")
            finally:
                prov.close()

        self.assertEqual(rule_deref_calls, [[cid_rule, cid_nf], [cid_rule]])
        self.assertNotIn("truncated", res_rule.metadata)
        self.assertEqual([d.doc_id for d in res_rule.documents], ["rule"])
        self.assertEqual(res_rule.documents[0].content, "full rule text => USE use safe api")

    def test_deref_protocol_batch_budget_markers_empty_fields_and_single_truncation(self) -> None:
        """Deref hydration handles un-trimmed short rules, markers, emptied fields, and single-ID truncation."""

        def run_case(
            hits: list[dict[str, object]],
            deref_handler: object,
        ) -> tuple[object, list[list[str]]]:
            calls: list[list[str]] = []

            class CaseProc:
                def start(self) -> object:
                    return self

                def initialize(self) -> dict[str, object]:
                    return {}

                def is_alive(self) -> bool:
                    return True

                def close(self) -> int:
                    return 0

                def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                    if name == "mem_project":
                        return {"full_text": "", "hits": hits}
                    if name == "mem_deref":
                        req_ids = list(arguments["ids"])
                        calls.append(req_ids)
                        return deref_handler(req_ids)  # type: ignore[operator]
                    raise AssertionError(f"unexpected tool {name}")

            with tempfile.TemporaryDirectory(prefix="norma-amb-proto-") as tmp:
                prov = NormaMemoryProvider(
                    NormaProviderConfig(data_dir=Path(tmp), max_tokens=4096),
                    process_factory=lambda _cmd, _wd, _to: CaseProc(),  # type: ignore[arg-type,return-value]
                )
                try:
                    res = prov.search("q")
                finally:
                    prov.close()
            return res, calls

        cid_rule = "c3:" + "1" * 64
        cid_other = "c3:" + "2" * 64
        other_claim = {
            "id": cid_other,
            "slot": "session:s:user.doc_other",
            "payload": {"fact": {"value": "second doc body"}},
        }
        rule_hits = [
            {"id": cid_rule, "slot": "session:s:user.doc_rule", "score_milli": 9000},
            {"id": cid_other, "slot": "session:s:user.doc_other", "score_milli": 5000},
        ]

        # 1. Short un-trimmed Rule in truncated multi-ID batch: NO false single re-fetch.
        short_rule = {
            "id": cid_rule,
            "slot": "session:s:user.doc_rule",
            "payload": {"rule": {"forbid": True, "rule": "partial", "redirect": "use safe api", "pin": False}},
        }

        def short_rule_handler(req_ids: list[str]) -> dict[str, object]:
            if req_ids == [cid_rule, cid_other]:
                return {"claims": [short_rule], "not_found": [], "truncated": True}
            if req_ids == [cid_other]:
                return {"claims": [other_claim], "not_found": [], "truncated": False}
            raise AssertionError(f"unexpected deref {req_ids}")

        res1, calls1 = run_case(rule_hits, short_rule_handler)
        self.assertEqual(calls1, [[cid_rule, cid_other], [cid_other]])
        self.assertNotIn("truncated", res1.metadata)  # type: ignore[attr-defined]
        self.assertEqual([d.doc_id for d in res1.documents], ["rule", "other"])  # type: ignore[attr-defined]
        self.assertEqual(
            [d.content for d in res1.documents],  # type: ignore[attr-defined]
            ["partial => USE use safe api", "second doc body"],
        )

        # 2. Rule with explicit ...[truncated] marker (consistent prefix) + missing 2nd ID (not in not_found).
        marker_rule = {
            "id": cid_rule,
            "slot": "session:s:user.doc_rule",
            "payload": {
                "rule": {
                    "forbid": False,
                    "rule": "Use deterministic...[truncated]",
                    "redirect": None,
                    "pin": False,
                }
            },
        }
        full_rule = {
            "id": cid_rule,
            "slot": "session:s:user.doc_rule",
            "payload": {
                "rule": {
                    "forbid": False,
                    "rule": "Use deterministic replay for all audits",
                    "redirect": None,
                    "pin": False,
                }
            },
        }

        def marker_handler(req_ids: list[str]) -> dict[str, object]:
            if req_ids == [cid_rule, cid_other]:
                return {"claims": [marker_rule], "not_found": [], "truncated": True}
            if req_ids == [cid_rule]:
                return {"claims": [full_rule], "not_found": [], "truncated": False}
            if req_ids == [cid_other]:
                return {"claims": [other_claim], "not_found": [], "truncated": False}
            raise AssertionError(f"unexpected deref {req_ids}")

        res2, calls2 = run_case(rule_hits, marker_handler)
        self.assertEqual(calls2, [[cid_rule, cid_other], [cid_rule], [cid_other]])
        self.assertNotIn("truncated", res2.metadata)  # type: ignore[attr-defined]
        self.assertEqual([d.doc_id for d in res2.documents], ["rule", "other"])  # type: ignore[attr-defined]
        self.assertEqual(
            [d.content for d in res2.documents],  # type: ignore[attr-defined]
            ["Use deterministic replay for all audits", "second doc body"],
        )

        # 3(a). Emptied fields (rule="", fact.value="", evidence="...[truncated]") recover on single-ID re-fetch.
        cid_a = "c3:" + "3" * 64
        cid_b = "c3:" + "4" * 64
        ab_hits = [
            {"id": cid_a, "slot": "session:s:user.doc_a", "score_milli": 9000},
            {"id": cid_b, "slot": "session:s:user.doc_b", "score_milli": 5000},
        ]
        claim_b = {
            "id": cid_b,
            "slot": "session:s:user.doc_b",
            "payload": {"fact": {"value": "sibling b body"}},
        }
        recovery_variants = [
            (
                {"id": cid_a, "slot": "session:s:user.doc_a", "payload": {"rule": {"forbid": False, "rule": "", "redirect": None, "pin": False}}},
                {"id": cid_a, "slot": "session:s:user.doc_a", "payload": {"rule": {"forbid": False, "rule": "recovered rule text", "redirect": None, "pin": False}}},
                "recovered rule text",
            ),
            (
                {"id": cid_a, "slot": "session:s:user.doc_a", "payload": {"fact": {"value": ""}}},
                {"id": cid_a, "slot": "session:s:user.doc_a", "payload": {"fact": {"value": "recovered fact value"}}},
                "recovered fact value",
            ),
            (
                {"id": cid_a, "slot": "session:s:user.doc_a", "evidence": "audit-ev...[truncated]", "payload": {"fact": {"value": "fact with clipped evidence"}}},
                {"id": cid_a, "slot": "session:s:user.doc_a", "evidence": "audit-evidence-full", "payload": {"fact": {"value": "fact with clipped evidence"}}},
                "fact with clipped evidence",
            ),
        ]
        for shrunk_a, full_a, expected_a in recovery_variants:
            def rec_handler(
                req_ids: list[str],
                _shrunk: dict[str, object] = shrunk_a,
                _full: dict[str, object] = full_a,
            ) -> dict[str, object]:
                if req_ids == [cid_a, cid_b]:
                    return {"claims": [_shrunk], "not_found": [], "truncated": True}
                if req_ids == [cid_a]:
                    return {"claims": [_full], "not_found": [], "truncated": False}
                if req_ids == [cid_b]:
                    return {"claims": [claim_b], "not_found": [], "truncated": False}
                raise AssertionError(f"unexpected deref {req_ids}")

            res_r, calls_r = run_case(ab_hits, rec_handler)
            self.assertEqual(calls_r, [[cid_a, cid_b], [cid_a], [cid_b]])
            self.assertNotIn("truncated", res_r.metadata)  # type: ignore[attr-defined]
            self.assertEqual([d.doc_id for d in res_r.documents], ["a", "b"])  # type: ignore[attr-defined]
            self.assertEqual([d.content for d in res_r.documents], [expected_a, "sibling b body"])  # type: ignore[attr-defined]

        # 3(b1). Single-ID deref still truncated with empty claims=[] (exceeds MAX_DEREF_BYTES): terminates, propagates truncated, fetches sibling.
        def empty_single_handler(req_ids: list[str]) -> dict[str, object]:
            if req_ids == [cid_a, cid_b]:
                return {
                    "claims": [{"id": cid_a, "slot": "session:s:user.doc_a", "payload": {"fact": {"value": ""}}}],
                    "not_found": [],
                    "truncated": True,
                }
            if req_ids == [cid_a]:
                return {"claims": [], "not_found": [], "truncated": True}
            if req_ids == [cid_b]:
                return {"claims": [claim_b], "not_found": [], "truncated": False}
            raise AssertionError(f"unexpected deref {req_ids}")

        res_b1, calls_b1 = run_case(ab_hits, empty_single_handler)
        self.assertEqual(calls_b1, [[cid_a, cid_b], [cid_a], [cid_b]])
        self.assertTrue(res_b1.metadata.get("truncated"))  # type: ignore[attr-defined]
        self.assertEqual([d.doc_id for d in res_b1.documents], ["b"])  # type: ignore[attr-defined]
        self.assertEqual(res_b1.documents[0].content, "sibling b body")  # type: ignore[attr-defined]

        # 3(b2). Single-ID deref still truncated with shrunk claim: terminates, propagates truncated, fetches sibling.
        shrunk_still = {
            "id": cid_a,
            "slot": "session:s:user.doc_a",
            "payload": {"rule": {"forbid": False, "rule": "still clipped...[truncated]", "redirect": None, "pin": False}},
        }

        def shrunk_single_handler(req_ids: list[str]) -> dict[str, object]:
            if req_ids == [cid_a, cid_b]:
                return {"claims": [shrunk_still], "not_found": [], "truncated": True}
            if req_ids == [cid_a]:
                return {"claims": [shrunk_still], "not_found": [], "truncated": True}
            if req_ids == [cid_b]:
                return {"claims": [claim_b], "not_found": [], "truncated": False}
            raise AssertionError(f"unexpected deref {req_ids}")

        res_b2, calls_b2 = run_case(ab_hits, shrunk_single_handler)
        self.assertEqual(calls_b2, [[cid_a, cid_b], [cid_a], [cid_b]])
        self.assertTrue(res_b2.metadata.get("truncated"))  # type: ignore[attr-defined]
        self.assertEqual([d.doc_id for d in res_b2.documents], ["a", "b"])  # type: ignore[attr-defined]
        self.assertEqual(
            [d.content for d in res_b2.documents],  # type: ignore[attr-defined]
            ["still clipped...[truncated]", "sibling b body"],
        )

    def test_live_mcp_deref_short_rule_and_oversized_claims(self) -> None:
        """Live `norma mcp` wire test for short-rule batch truncation and >16 KiB Rule/Procedure claims."""
        live_bin = _find_live_norma_bin()
        if live_bin is None:
            self.skipTest("live Norma v2 binary not built")

        class DeterministicProjectLiveProxy:
            """Fixes mem_project hit order while forwarding mem_deref to the real NormaMcpProcess."""

            def __init__(
                self,
                real_proc: NormaMcpProcess,
                hits: list[dict[str, object]],
                recorded_derefs: list[list[str]],
            ) -> None:
                self._real = real_proc
                self._hits = hits
                self._recorded = recorded_derefs

            def start(self) -> object:
                return self

            def initialize(self) -> dict[str, object]:
                return {}

            def is_alive(self) -> bool:
                return self._real.is_alive()

            def close(self) -> int:
                return 0

            def call_tool(self, name: str, arguments: dict[str, object]) -> dict[str, object]:
                if name == "mem_project":
                    return {"full_text": "", "hits": self._hits}
                if name == "mem_deref":
                    self._recorded.append(list(arguments.get("ids") or []))
                return self._real.call_tool(name, arguments)

        with tempfile.TemporaryDirectory(prefix="norma-amb-live-deref-") as tmp:
            store_dir = Path(tmp) / "store"
            store_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
            real_proc = NormaMcpProcess(
                [str(live_bin), "--data-dir", str(store_dir), "mcp", "--durability", "bulk"],
                work_dir=store_dir,
                timeout_s=30.0,
            )
            real_proc.start()
            try:
                real_proc.initialize()

                # 1. Short rule ("partial") + large-evidence 2nd claim -> batch deref truncated=True,
                #    returns identical rule as single deref, search() returns both docs without truncated.
                sp1 = "live_short_rule"
                c_r0 = real_proc.call_tool(
                    "mem_claim",
                    {
                        "space": sp1,
                        "slot": "session:s:user.doc_r0",
                        "kind": "rule",
                        "rule": "partial",
                        "trust": "verified",
                        "evidence": "amb:r0",
                    },
                )
                id_r0 = c_r0["claim"]["id"]
                c_f1 = real_proc.call_tool(
                    "mem_claim",
                    {
                        "space": sp1,
                        "slot": "session:s:user.doc_f1",
                        "kind": "fact",
                        "value": "second doc value",
                        "trust": "verified",
                        "evidence": "e" * 15500,
                    },
                )
                id_f1 = c_f1["claim"]["id"]

                batch_r = real_proc.call_tool("mem_deref", {"space": sp1, "ids": [id_r0, id_f1]})
                single_r = real_proc.call_tool("mem_deref", {"space": sp1, "ids": [id_r0]})
                self.assertTrue(batch_r.get("truncated"))
                self.assertEqual(len(batch_r.get("claims") or []), 1)
                self.assertFalse(single_r.get("truncated"))
                self.assertEqual(batch_r["claims"][0], single_r["claims"][0])

                deref_calls_1: list[list[str]] = []
                hits_1 = [
                    {"id": id_r0, "slot": "session:s:user.doc_r0", "score_milli": 9000},
                    {"id": id_f1, "slot": "session:s:user.doc_f1", "score_milli": 5000},
                ]
                prov1 = NormaMemoryProvider(
                    NormaProviderConfig(data_dir=store_dir, space_id=sp1, max_tokens=4096),
                    process_factory=lambda _c, _w, _t: DeterministicProjectLiveProxy(real_proc, hits_1, deref_calls_1),  # type: ignore[arg-type,return-value]
                )
                try:
                    res1 = prov1.search("partial")
                finally:
                    prov1.close()

                self.assertEqual(deref_calls_1, [[id_r0, id_f1], [id_f1]])
                self.assertNotIn("truncated", res1.metadata)
                self.assertEqual([d.doc_id for d in res1.documents], ["r0", "f1"])
                self.assertEqual([d.content for d in res1.documents], ["partial", "second doc value"])

                # 2. Oversized rule (>16 KiB) + 2nd claim -> single deref returns claims=[], truncated=True;
                #    search() sets metadata["truncated"]=True and still returns 2nd doc.
                sp2 = "live_big_rule"
                c_br = real_proc.call_tool(
                    "mem_claim",
                    {
                        "space": sp2,
                        "slot": "session:s:user.doc_bigrule",
                        "kind": "rule",
                        "rule": "R" * 17000,
                        "trust": "verified",
                        "evidence": "amb:br",
                    },
                )
                id_br = c_br["claim"]["id"]
                c_sib1 = real_proc.call_tool(
                    "mem_claim",
                    {
                        "space": sp2,
                        "slot": "session:s:user.doc_sib1",
                        "kind": "fact",
                        "value": "sibling after big rule",
                        "trust": "verified",
                        "evidence": "amb:sib1",
                    },
                )
                id_sib1 = c_sib1["claim"]["id"]

                single_br = real_proc.call_tool("mem_deref", {"space": sp2, "ids": [id_br]})
                self.assertEqual(single_br.get("claims"), [])
                self.assertTrue(single_br.get("truncated"))

                deref_calls_2: list[list[str]] = []
                hits_2 = [
                    {"id": id_br, "slot": "session:s:user.doc_bigrule", "score_milli": 9000},
                    {"id": id_sib1, "slot": "session:s:user.doc_sib1", "score_milli": 5000},
                ]
                prov2 = NormaMemoryProvider(
                    NormaProviderConfig(data_dir=store_dir, space_id=sp2, max_tokens=4096),
                    process_factory=lambda _c, _w, _t: DeterministicProjectLiveProxy(real_proc, hits_2, deref_calls_2),  # type: ignore[arg-type,return-value]
                )
                try:
                    res2 = prov2.search("sibling")
                finally:
                    prov2.close()

                self.assertTrue(res2.metadata.get("truncated"))
                self.assertEqual([d.doc_id for d in res2.documents], ["sib1"])
                self.assertEqual(res2.documents[0].content, "sibling after big rule")

                # 3. Oversized procedure (>16 KiB) + 2nd claim -> single deref returns claims=[], truncated=True;
                #    search() sets metadata["truncated"]=True and still returns 2nd doc.
                sp3 = "live_big_proc"
                c_bp = real_proc.call_tool(
                    "mem_claim",
                    {
                        "space": sp3,
                        "slot": "session:s:user.doc_bigproc",
                        "kind": "procedure",
                        "triggers": ["run"],
                        "steps": ["S" * 9000, "T" * 9000],
                        "expect": "green",
                        "trust": "verified",
                        "evidence": "amb:bp",
                    },
                )
                id_bp = c_bp["claim"]["id"]
                c_sib2 = real_proc.call_tool(
                    "mem_claim",
                    {
                        "space": sp3,
                        "slot": "session:s:user.doc_sib2",
                        "kind": "fact",
                        "value": "sibling after big proc",
                        "trust": "verified",
                        "evidence": "amb:sib2",
                    },
                )
                id_sib2 = c_sib2["claim"]["id"]

                single_bp = real_proc.call_tool("mem_deref", {"space": sp3, "ids": [id_bp]})
                self.assertEqual(single_bp.get("claims"), [])
                self.assertTrue(single_bp.get("truncated"))

                deref_calls_3: list[list[str]] = []
                hits_3 = [
                    {"id": id_bp, "slot": "session:s:user.doc_bigproc", "score_milli": 9000},
                    {"id": id_sib2, "slot": "session:s:user.doc_sib2", "score_milli": 5000},
                ]
                prov3 = NormaMemoryProvider(
                    NormaProviderConfig(data_dir=store_dir, space_id=sp3, max_tokens=4096),
                    process_factory=lambda _c, _w, _t: DeterministicProjectLiveProxy(real_proc, hits_3, deref_calls_3),  # type: ignore[arg-type,return-value]
                )
                try:
                    res3 = prov3.search("sibling")
                finally:
                    prov3.close()

                self.assertTrue(res3.metadata.get("truncated"))
                self.assertEqual([d.doc_id for d in res3.documents], ["sib2"])
                self.assertEqual(res3.documents[0].content, "sibling after big proc")
            finally:
                real_proc.close()


if __name__ == "__main__":
    unittest.main()
