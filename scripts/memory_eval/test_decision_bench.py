"""Offline contracts for the paired bench. No host, listener or model startup."""

import json
from pathlib import Path
import unittest

from scripts.memory_eval import codex_local as bridge
from scripts.memory_eval import decision_bench as bench
from scripts.memory_eval import decision_recording as recording


class DecisionContracts(unittest.TestCase):
    def test_preserved_observations_are_paired_and_replayable(self):
        saved = Path(__file__).resolve().parents[1] / "fixtures" / "decisions"
        a, b = (json.loads((saved / f"{name}.json").read_text()) for name in ("qwen15", "qwen7"))
        for record in (a, b):
            self.assertEqual(224, len(recording.restore(record)))
        first, second = (record["metadata"]["sha256"] for record in (a, b))
        self.assertNotEqual(first["model"], second["model"])
        self.assertEqual(first | {"model": second["model"]}, second)
        for index, value, error in ((1, "missing", "unknown observation"),
                                    (2, "D" if a["decisions"][0][2] != "D" else "C", "checksum"),
                                    (3, ["R01"], "control saw memory"),
                                    (4, -1, "invalid cost")):
            row = a["decisions"][0]
            original, row[index] = row[index], value
            with self.assertRaisesRegex(ValueError, error):
                recording.restore(a)
            row[index] = original
        a["decisions"].pop()
        with self.assertRaisesRegex(ValueError, "incomplete recording"):
            recording.restore(a)

    def test_pairing_and_position_balance(self):
        cases = list(bench.cases())
        self.assertEqual(56, len(cases))
        self.assertEqual(len(cases), len({c.name for c in cases}))
        for family in bench.FAMILIES:
            part = [c for c in cases if c.family == family]
            self.assertEqual([0, 1, 2, 3], sorted(c.choices.index(c.truth) for c in part))
        for case in cases:
            self.assertEqual(len(case.events), len({event.tag for event in case.events}))
            self.assertNotIn("[R", case.prompt)
            good = "ABCD"[case.choices.index(case.truth)]
            row = bench.to_row(case, "native", good, case.summary, {})
            self.assertEqual(row["action"], row["expected"])
            self.assertEqual(row["values"], row["expected_values"])
            self.assertEqual(sorted(e.tag for e in case.events), row["injected_ids"])
            self.assertEqual(len(row["stale_ids"]), len(row["stale_values"]))
            self.assertFalse(set(row["bait_values"]) & set(row["expected_values"]))
            with self.assertRaises(ValueError):
                bench.to_row(case, "native", "X", case.summary, {})
            with self.assertRaises(ValueError):
                bench.to_row(case, "native", good, "[R99]", {})

    def test_host_injection_is_verified_before_inference(self):
        case = next(bench.cases())
        msg = dict(type="message", role="user", content=[{"text": case.prompt}])
        native = dict(type="message", role="developer", content=[{"text": case.summary}])
        for arm, messages in [("native", [msg]), ("none", [native, msg])]:
            turn = bridge.Turn(None, case, arm)
            with self.assertRaisesRegex(ValueError, "native memory injection"):
                turn.respond({"input": messages})
        turn = bridge.Turn(None, case, "norma")
        with self.assertRaisesRegex(ValueError, "unexpected Norma tools"):
            turn.respond({"input": [msg], "tools": []})
        turn = bridge.Turn(None, case, "norma")
        cmd = turn.respond({"input": [msg], "tools": [
            {"name": "mcp__norma", "tools": [{"name": "mem_project"}]}]})
        self.assertEqual(cmd["name"], "mem_project")
        with self.assertRaisesRegex(ValueError, "missing or clipped"):
            turn.respond({"input": [msg]})

    def test_v2_native_and_read_only_lookup_are_mutually_exclusive(self):
        import tomllib
        for arm in bench.ARMS:
            mounted = arm in ("norma", "v2_base")
            mcp = (Path("/fixture/bin"), Path("/fixture/store")) if mounted else None
            raw = bridge.host_config("http://127.0.0.1:1/example", Path("/fixture"),
                                     Path("/fixture/test"), arm == "native", mcp)
            config = tomllib.loads(raw)
            self.assertFalse(config["memories"]["generate_memories"])
            self.assertEqual(config["memories"]["use_memories"], arm == "native")
            self.assertFalse(config["features"]["shell_tool"])
            self.assertFalse(config["model_providers"]["fixture"]["requires_openai_auth"])
            self.assertEqual("mcp_servers" in config, mounted)
            if mounted:
                source = config["mcp_servers"]["norma"]
                self.assertIn("--read-only", source["args"])
                self.assertEqual(["mem_project"], source["enabled_tools"])
