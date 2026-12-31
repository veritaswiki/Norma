"""Policy regressions at the public process boundary, using disposable synthetic stores."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from scripts.memory_eval.eval_mcp_tool_calling import McpStdioClient, sanitized_env

BIN = str(Path(os.environ.get("NORMA_BIN", "target/release/norma")).resolve())


class MemoryPolicy(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.store = self.root / "store"
        self.env = sanitized_env(tmp.name)

    def server(self, **opts):
        return McpStdioClient(BIN, str(self.store), self.env, 10, **opts)

    def cli(self, *args):
        p = subprocess.run([BIN, "--data-dir", self.store, *args, "--json"], env=self.env,
                           capture_output=True, text=True, input="", timeout=15)
        self.assertEqual(p.returncode, 0, p.stderr)
        return json.loads(p.stdout)

    def call(self, client, tool, *, error=None, **args):
        ok, data, message = client.call_tool(tool, args)
        if error is None:
            self.assertTrue(ok, message)
            return data
        self.assertFalse(ok, data)
        self.assertIn(error, message)

    def observed(self, client, slot, value, **args):
        return self.call(client, "mem_claim", slot=slot, value=value, trust="verified",
                         evidence="synthetic:observation", **args)["claim"]

    def silent(self, result):
        self.assertEqual([], result["hits"])
        self.assertFalse(result.get("conflicts"))
        self.assertFalse(result.get("overflow_handles"))
        self.assertFalse(result.get("emitted_blobs"))
        self.assertEqual("", result["full_text"])
        self.assertEqual(0, result["tokens_used"])
        self.assertEqual([], result["emitted_claim_ids"])
        self.assertEqual([], result["emitted_conflict_ids"])
        for name in ("prefix_block", "delta_block", "delta_since_block", "handles_block"):
            self.assertFalse(result.get(name))

    def test_default_silence_cursors_snapshot_and_query_local_kv(self):
        with self.server() as client:
            first = self.observed(client, "ship.port", "orchid")
            self.observed(client, "editor.theme", "auburn")
            self.observed(client, "payment.mode", "coral")
            self.observed(client, "payment.mode", "saffron")
            self.observed(client, "invoice.memo", "foggy", lease_seconds=0)
            for opts in ({}, dict(query="  "), dict(query="quasar"), dict(active_entities=["  "]),
                         dict(query="quasar", reveal_contested=True, since_seq=0, verbose=True)):
                with self.subTest(opts=opts):
                    self.silent(self.call(client, "mem_project", **opts))
            snapshot = self.call(client, "mem_project", snapshot=True)
            self.assertIn("auburn", snapshot["full_text"])
            self.assertIn("orchid", snapshot["full_text"])
            self.assertIn("ARBITRATION_REQUIRED", snapshot["full_text"])
            for _ in range(2):
                hit = self.call(client, "mem_project", query="ship.port")
                self.assertEqual([first["id"]], hit["emitted_claim_ids"])
                self.assertIn("orchid", hit["full_text"])
                self.assertNotIn("auburn", hit["full_text"])
                for opts in (dict(query="quasar"), dict(query="quasar", since_seq=0)):
                    self.silent(self.call(client, "mem_project", known_prefix_hash=hit["prefix_hash"], **opts))
                cached = self.call(client, "mem_project", query="ship.port", known_prefix_hash=hit["prefix_hash"])
                self.assertTrue(cached["prefix_unchanged"])
                self.assertEqual(cached["emitted_claim_ids"], [])
                self.assertNotIn("orchid", cached["full_text"])
                update = self.call(client, "mem_project", query="ship.port", since_seq=0,
                                   known_prefix_hash=snapshot["prefix_hash"], verbose=True)
                self.assertEqual([first["id"]], update["emitted_claim_ids"])
                self.assertIn("orchid", update["full_text"])
                for hidden in ("auburn", "payment", "invoice", "foggy"):
                    self.assertNotIn(hidden, update["full_text"])
                self.silent(self.call(client, "mem_project"))
        with self.server(read_only=True) as client:
            self.silent(self.call(client, "mem_project", query="quasar", verbose=True))

    def test_relevance_threshold_and_receipts(self):
        with self.server() as client:
            for n in range(25):
                self.observed(client, f"rain.note{n}", f"rainfall {n}")
            for threshold in (999999, 1200, 999999):
                frame = self.call(client, "mem_project", query="rain", limit=25, max_tokens=128,
                                  min_score_milli=threshold, include_evidence=True)
                if threshold == 1200:
                    self.assertGreater(len(frame["hits"]), len(frame["emitted_claim_ids"]))
                    self.assertTrue(frame["emitted_claim_ids"])
                    self.assertEqual(set(frame["emitted_claim_ids"]),
                                     {h["id"] for h in frame["hits"] if h["id"][:11] in frame["full_text"]})
                else:
                    self.silent(frame)
                    self.assertFalse(frame["evidence"]["sufficient"])
            self.call(client, "mem_project", query="rain", min_score_milli=0, error="min_score_milli")
            self.observed(client, "rain.monday", "sunny")
            self.observed(client, "rain.monday", "cloudy")
            conflict = self.call(client, "mem_project", query="rain.monday")
            self.assertEqual([conflict["conflicts"][0]["conflict_id"]], conflict["emitted_conflict_ids"])
            self.assertNotIn("sunny", conflict["full_text"])
            self.assertNotIn("cloudy", conflict["full_text"])


if __name__ == "__main__":
    unittest.main()
