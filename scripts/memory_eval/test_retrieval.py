"""Offline v2 transcript checks. No external datasets or model endpoint."""

import json
import os
from pathlib import Path
import tempfile
import unittest

from scripts.memory_eval import conflict_evidence, domain_recall, retrieval, score_long

BIN = str(Path(os.environ.get("NORMA_BIN", "target/release/norma")).resolve())


class SessionRetrieval(unittest.TestCase):
    def test_domain_reference_ranks_text_without_label_leakage(self):
        label = domain_recall.CASES[0].slot
        control = [dict(mode="literal", space="en", query=label, case=label),
                   dict(mode="opaque", space="zh", query=label, case=label)]
        for seed in (1, 2):
            report = domain_recall.lexical_reference(control, seed)
            self.assertEqual(2, report["total"]["queries"])
            self.assertEqual(2 * len(domain_recall.CASES), report["literal_controls"])
            self.assertEqual(report["literal_controls"], report["literal_found"])
            self.assertEqual(1, report["modes"]["literal"]["top1"])
            self.assertEqual(0, report["modes"]["opaque"]["found@8"])
            self.assertEqual(2 * len(domain_recall.NEGATIVES), report["negative_queries"])

    def test_blinding_discards_labels_and_future_turns(self):
        row = {
            "question": "What was the port?",
            "question_date": "2024/12/20 (Fri) 10:00",
            "haystack_dates": ["2024/12/19 (Thu) 11:00", "2024/12/20 (Fri) 10:01"],
            "haystack_sessions": [
                [{"role": "user", "content": "Old value", "has_answer": True}],
                [{"role": "assistant", "content": "Future value"}],
            ],
            "answer_session_ids": ["answer"],
            "answer": "label",
        }
        query, records = retrieval.blinded(row)
        self.assertEqual(query, row["question"])
        self.assertEqual(len(records), 1)
        self.assertRegex(records[0][0], r"^s[0-9a-f]{10}$")
        self.assertEqual(records[0][2], [("user", "Old value")])
        row["haystack_sessions"][0][0]["has_answer"] = False
        self.assertEqual(retrieval.blinded(row), (query, records))
        self.assertEqual(len(retrieval.blinded(row, True)[1]), 2)

    def test_parts_preserve_utf8_no_drop_or_overlap(self):
        for limit in (4, 7, 19, 289, 320):
            text = ("前端🚀  multiple spaces\n🧪é" + "x" * 67) * 10
            parts = list(retrieval.text_parts(text, limit))
            self.assertEqual("".join(parts), text)
            self.assertTrue(all(0 < len(p.encode()) <= limit for p in parts))

    def test_source_positions_cannot_alias_a_different_session(self):
        for invalid in ([-1], [2], [True], [0, 0]):
            row = {"compiled": {"256": {"origins": invalid}}}
            with self.subTest(positions=invalid), self.assertRaises(ValueError):
                score_long.context_metrics(row, [3, 7], {7})
        self.assertEqual(score_long.source_ids([3, 7], [1, 0]), [7, 3])

    def test_replay_order_keeps_ranking_and_rendered_sources(self):
        queries = ("tangerine", "水位线", "hydrology 2025-08-15", "nocturne", "quartzite", "paintmarker")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for i, query in enumerate(queries):
                records = []
                for n in range(128):
                    word = query.split()[0] if n == 117 else "neutral"
                    messages = [("user", f"transcript {n}"), ("assistant", f"label {n} {word}")]
                    records.append((f"s{n:010x}", "2025/07/12 (Sat) 13:15", messages))
                (root / str(i)).write_text(json.dumps([query, records]))

            def replay(name, order):
                output = root / name
                retrieval.run(Path(BIN), root, output, order, workers=2)
                return {row["i"]: row for row in map(json.loads, output.read_text().splitlines())}

            order = range(len(queries))
            rows = replay("forward", order)
            self.assertEqual(set(rows), set(order))
            self.assertEqual(rows, replay("reverse", reversed(order)))
            for row in rows.values():
                self.assertEqual(row["errors"], [])
                self.assertEqual(row["turns"], 256)
                self.assertEqual(row["rank"][0], 117)
                for budget in retrieval.BUDGETS:
                    self.assertIn(117, row["compiled"][str(budget)]["ranked_visible"])

    def test_prefix_needs_a_ranked_hit_and_sessions_are_deduplicated(self):
        records = [
            ("s0123456789", "", [("user", "hydrology"), ("assistant", "hydrology summary")]),
            ("s9876543210", "", [("user", "violet umbrella")]),
        ]
        row = retrieval.retrieve(BIN, "hydrology", records)
        self.assertEqual((row["rank"], row["turns"], row["hits"], row["unmapped"]), ([0], 3, 2, 0))
        self.assertEqual(row["compiled"][1200]["origins"], [])
        self.assertEqual(row["compiled"][1200]["ranked_visible"], [0])
        scores = score_long.context_metrics(json.loads(json.dumps(row)), [2, 3], {2})
        self.assertFalse(scores["delta_coverage_1200"])
        self.assertTrue(scores["visible_coverage_1200"])
        self.assertNotIn("visible_coverage_1200", score_long.context_metrics({}, [2, 3], {2}))
        empty = retrieval.retrieve(BIN, "quartzite", records)
        self.assertFalse(empty["rank"])
        self.assertFalse(empty["compiled"][1200]["ranked_visible"])

    def test_long_turn_tail_and_iso_date_are_searchable_after_reopen(self):
        records = [(f"s{i:010x}", "", [("user", f"neutral entry {i}")]) for i in range(30)]
        records.append(("sffffffffff", "2024/11/15 (Fri) 08:00", [
            ("assistant", "构建记录 🧪 " * 180 + "tangerine"),
        ]))
        row = retrieval.retrieve(BIN, "tangerine 2024-11-15", records)
        self.assertEqual(row["rank"][0], 30)
        self.assertEqual(row["turns"], len(records))
        self.assertGreater(row["parts"], row["turns"])
        self.assertIn(30, row["compiled"][1200]["origins"])
        for budget, data in row["compiled"].items():
            self.assertLessEqual(data["estimate"], budget)
            self.assertTrue(set(data["origins"]) <= set(data["ranked_visible"]))
        self.assertNotIn("tangerine", json.dumps(row))

    def test_prediction_and_answer_line_control_use_v2(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            records = [("s0123456789", "", [("user", "hydrology")])]
            (root / "0").write_text(json.dumps(["hydrology", records]))
            row = retrieval.predict((BIN, root, 0))
            self.assertEqual(row["errors"], [])
            self.assertEqual(row["protocol"], "v2-transcript")
            self.assertEqual(row["rank"], [0])
            (root / "input0").write_text(json.dumps([["violet umbrella", "hydrology"], ["hydrology"]]))
            _, _, _, predictions = conflict_evidence.predict((BIN, root, 0))
            self.assertEqual(predictions[0]["candidate"], [1])


if __name__ == "__main__":
    unittest.main()
