#!/usr/bin/env python3
"""Deterministic regression and live-binary tests for packaging/amb-adapter."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
import textwrap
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


if __name__ == "__main__":
    unittest.main()
