#!/usr/bin/env python3
"""Live-binary regression tests for scripts/memory_eval/{retrieval,conflict_evidence,state,load_probe}.py."""

from __future__ import annotations

import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
import unittest

EVAL_DIR = Path(__file__).resolve().parent
REPO_ROOT = EVAL_DIR.parents[1]
if str(EVAL_DIR) not in sys.path:
    sys.path.insert(0, str(EVAL_DIR))

import conflict_evidence  # noqa: E402
import load_probe  # noqa: E402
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
        for budget in retrieval.BUDGETS:
            self.assertIn(0, out["compiled"][budget]["origins"])
            self.assertLessEqual(out["compiled"][budget]["estimate"], budget)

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
        api = runpy.run_path(str(REPO_ROOT / "scripts" / "verify-memory-value.py"))
        batch = list(state.fixtures())[:2]
        with tempfile.TemporaryDirectory(prefix="norma-state-v2-") as home:
            env = api["sanitized_env"](home)
            store = api["make_data_dir"](home, "store")
            with api["McpSession"](binary, store, env, home, 30) as session:
                for space, events, _ in batch:
                    state.write_events(api, session, space, events)
                first = state.measure(api, session, batch)
            with api["McpSession"](binary, store, env, home, 30) as session:
                second = state.measure(api, session, batch, True)
            self.assertEqual(first, second)
            exact_report = [
                r for r in first if r["case"][2:] == ["exact", "report"]
            ]
            self.assertEqual(len(exact_report), 12)
            self.assertTrue(all(r["ok"] for r in exact_report))

    def test_load_probe_stdio_worker_pool_v2(self) -> None:
        binary = _resolve_norma_bin()
        api = runpy.run_path(str(REPO_ROOT / "scripts" / "verify-memory-value.py"))
        with tempfile.TemporaryDirectory(prefix="norma-probe-v2-") as home:
            env = api["sanitized_env"](home)
            store_dir = api["make_data_dir"](home, "store")
            with api["McpSession"](binary, store_dir, env, home, 30) as session:
                for i in range(12):
                    api["mem_claim"](
                        session, "probe", f"service{i}", "location", f"zone{i}"
                    )
            row = load_probe.one(
                binary, env, home, "A", rate=16, repeat=0, seconds=1, worker_count=2
            )
            self.assertEqual(row["n"], 16)
            self.assertEqual(row["ok"], 16)
            self.assertEqual(row["drops"], 0)
            self.assertEqual(row["timeouts"], 0)
            self.assertGreater(row["writes"]["ok"], 0)
            self.assertGreater(row["reads"]["ok"], 0)


if __name__ == "__main__":
    unittest.main()
