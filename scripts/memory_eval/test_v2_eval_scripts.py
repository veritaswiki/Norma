#!/usr/bin/env python3
"""Live-binary regression tests for scripts/memory_eval/{retrieval,conflict_evidence,state,load_probe}.py."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

EVAL_DIR = Path(__file__).resolve().parent
REPO_ROOT = EVAL_DIR.parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))
if str(EVAL_DIR) not in sys.path:
    sys.path.insert(0, str(EVAL_DIR))

import conflict_evidence  # noqa: E402
import load_probe  # noqa: E402
from scripts.memory_eval import restart_probe  # noqa: E402
import retrieval  # noqa: E402
import state  # noqa: E402


def _resolve_norma_bin() -> str:
    env_bin = os.environ.get("NORMA_BIN")
    candidates = [Path(env_bin)] if env_bin else []
    candidates.append(REPO_ROOT / "target" / "release" / "norma")
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return str(cand.resolve())
    raise FileNotFoundError("NORMA_BIN / target/release/norma not found")


class MemoryEvalV2ScriptsTests(unittest.TestCase):
    def test_retrieval_index_and_retrieve_v2(self) -> None:
        binary = _resolve_norma_bin()
        records = [
            (
                "s0000000001",
                "2026-01-10",
                [
                    ("user", "We moved our primary PostgreSQL cluster to eu-central-1."),
                    ("assistant", "Noted: primary PostgreSQL cluster is in eu-central-1."),
                ],
            ),
            (
                "s0000000002",
                "2026-01-12",
                [
                    ("user", "Artifact retention policy is 45 days in object storage."),
                    ("assistant", "Recorded 45-day artifact retention."),
                ],
            ),
            (
                "s0000000003",
                "2026-01-15",
                [
                    ("user", "Outbound mail delivery runs through Postmark TLS."),
                ],
            ),
        ]
        out = retrieval.retrieve(binary, "Where is the PostgreSQL cluster located?", records)
        self.assertEqual(out["turns"], 5)
        self.assertEqual(out["unmapped"], 0)
        self.assertGreaterEqual(len(out["rank"]), 1)
        self.assertEqual(out["rank"][0], 0)
        self.assertEqual(out["protocol"], "v2-transcript")
        for budget in retrieval.BUDGETS:
            frame = out["compiled"][budget]
            # A ranked line may be in the stable prefix rather than the delta.
            self.assertIn(0, frame["ranked_visible"])
            self.assertLessEqual(set(frame["origins"]), set(frame["ranked_visible"]))
            self.assertLessEqual(frame["estimate"], budget)

    def test_conflict_evidence_predict_v2(self) -> None:
        binary = _resolve_norma_bin()
        with tempfile.TemporaryDirectory(prefix="norma-ce-v2-") as tmp:
            src = Path(tmp)
            lines = [
                "Gateway request timeout is configured to 15 seconds.",
                "Redis hot cache uses allkeys-lru eviction.",
                "Production rollout requires security lead approval.",
            ]
            questions = [
                "What is the gateway request timeout?",
                "Which cache eviction policy does Redis use?",
            ]
            (src / "input0").write_text(
                json.dumps([lines, questions]), encoding="utf-8"
            )
            idx, _ch, _qh, rows = conflict_evidence.predict((binary, src, 0))
            self.assertEqual(idx, 0)
            self.assertEqual(len(rows), 2)
            self.assertIn(0, rows[0]["candidate"][:2])
            self.assertIn(1, rows[1]["candidate"][:2])

    def test_state_epistemic_families_and_cold_reopen_v2(self) -> None:
        binary = _resolve_norma_bin()
        batch = list(state.fixtures())[:2]
        with tempfile.TemporaryDirectory(prefix="norma-state-v2-") as home:
            env = state.sanitized_env(home)
            store = str(Path(home) / "store")
            with state.McpStdioClient(binary, store, env, 30) as session:
                for space, events, _ in batch:
                    state.write_events(session, space, events)
                first = state.measure(session, batch)
            with state.McpStdioClient(binary, store, env, 30) as session:
                second = state.measure(session, batch, True)
            self.assertEqual(first, second)
            exact_report = [
                r for r in first if r["case"][2:] == ["exact", "report"]
            ]
            self.assertEqual(len(exact_report), 12)
            self.assertTrue(all(r["ok"] for r in exact_report))

    def test_load_probe_stdio_worker_pool_v2(self) -> None:
        binary = _resolve_norma_bin()
        with tempfile.TemporaryDirectory(prefix="norma-probe-v2-") as home:
            env = state.sanitized_env(home)
            # The probe seeds all 100 slots before opening its worker pool.
            row = load_probe.one(
                binary, env, home, "A", rate=16, repeat=0, seconds=1, clients=2
            )
            self.assertTrue(row["consistent"])
            self.assertEqual(row["n"], 16)
            self.assertEqual(row["ok"], 16)
            self.assertEqual(row["drops"], 0)
            self.assertEqual(row["timeouts"], 0)
            self.assertGreater(row["writes"]["ok"], 0)
            self.assertGreater(row["reads"]["ok"], 0)

    def test_restart_probe_smoke_v2(self) -> None:
        binary = _resolve_norma_bin()
        report = restart_probe.evaluate(binary, trials=2, seed=restart_probe.SEED)
        self.assertTrue(report["ok"])
        self.assertEqual(report["changed"], 0)
        self.assertEqual(report["writes"], 2 * restart_probe.BATCHES * restart_probe.WRITES)
        self.assertEqual(
            report["comparisons"],
            2 * restart_probe.BATCHES * len(restart_probe.QUERIES),
        )


if __name__ == "__main__":
    unittest.main()
