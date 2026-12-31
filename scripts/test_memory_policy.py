"""Policy regressions at the public process boundary, using disposable synthetic stores."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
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
                         evidence="synthetic:observation", source_role="observation", **args)["claim"]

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


    def test_body_clipping_never_attests_to_unsent_claims(self):
        with self.server() as c:
            ids = {self.observed(c, f"catalog.item{i}", f"hydrology {i} " + "river " * 58)["id"]
                   for i in range(96)}
            for verbose in (False, True):
                small = self.call(c, "mem_project", query="hydrology", limit=96, max_tokens=256,
                                  verbose=verbose)
                sent = set(small["emitted_claim_ids"])
                self.assertTrue(sent)
                self.assertEqual({k for k in ids if k[:11] in small["full_text"]}, sent)
                clipped = self.call(c, "mem_project", query="hydrology", limit=96,
                                    max_tokens=16384, verbose=verbose)
                self.assertTrue(clipped["truncated"])
                self.assertIs(clipped["audit_complete"], False)
                self.assertNotIn("emitted_claim_ids", clipped)
                self.assertNotIn("emitted_conflict_ids", clipped)
                self.assertIn("hydrology", clipped["full_text"])
                self.assertLessEqual(len(json.dumps(clipped, separators=(",", ":")).encode()), 32768)

    def test_user_branch_directory_isolation_idempotency_and_explain(self):
        base = dict(workspace="ws", repo="demo", user="alice", branch="feature/one", dir="src/app")
        slot = "lint.formatter"
        with self.server() as c:
            fallback = self.observed(c, slot, "global")
            one = self.observed(c, slot, "indigo", **base, idempotency_key="retry")
            again = self.observed(c, slot, "indigo", **base, idempotency_key="retry")
            self.assertEqual(one, again)
            variants = [(dict(base, user="bob"), "sienna"), (dict(base, branch="release"), "amber"),
                        (dict(base, dir="src/apps"), "cobalt"), (dict(base, dir="src/app/inner"), "jade")]
            records = [(scope, self.observed(c, slot, value, **scope, idempotency_key="retry"))
                       for scope, value in variants]
            all_ids = {r["id"] for r in [fallback, one] + [r for _, r in records]}
            self.assertEqual(6, len(all_ids))
            for scope, active in ([(base, one), (dict(base, dir="src/app/index"), one),
                                  (dict(base, dir="src/appservice"), fallback),
                                  (dict(base, user="carol"), fallback), ({}, fallback)] + records) * 2:
                with self.subTest(scope=scope):
                    lookup = self.call(c, "mem_project", query=slot, explain=True, **scope)
                    self.assertEqual([active["id"]], lookup["emitted_claim_ids"])
                    for rid in all_ids - {active["id"], fallback["id"], one["id"] if active == records[-1][1] else ""}:
                        self.assertNotIn(rid, json.dumps(lookup))
                    delta = self.call(c, "mem_project", query=slot, **scope, since_seq=0)
                    self.assertEqual([active["id"]], delta["emitted_claim_ids"])
                    snap = self.call(c, "mem_project", snapshot=True, **scope)
                    self.assertEqual([active["id"]], snap["emitted_claim_ids"])
            hidden = self.observed(c, "hidden.probe", "do-not-mix", **base)
            miss = self.call(c, "mem_project", query="hidden.probe", **dict(base, user="bob"),
                             verbose=True, explain=True)
            self.silent(miss)
            self.assertNotIn(hidden["id"], json.dumps(miss))
            self.assertNotIn(hidden["slot"], json.dumps(miss))
            self.assertEqual(0, miss["explanation"]["total_candidates"])
            secret = self.call(c, "mem_claim", slot="writer.label", value="other", session="worker-1")["claim"]
            other = self.call(c, "mem_project", query="writer.label", session="worker-2", explain=True)
            self.assertNotIn(secret["id"], json.dumps(other))
            self.assertEqual(0, other["explanation"]["total_candidates"])
            local = self.call(c, "mem_project", query="writer.label", session="worker-1", explain=True)
            self.assertEqual(secret["id"], local["explanation"]["excluded"][0]["claim_id"])
        self.cli("admin", "compact")
        with self.server(read_only=True) as c:
            cold = self.call(c, "mem_project", query=slot, **base)
            self.assertEqual([one["id"]], cold["emitted_claim_ids"])
        cli = self.cli("project", "--query", slot, "--user", "alice", "--branch", "feature/one",
                       "--workspace", "ws", "--repo", "demo", "--dir", "src/app/home")
        self.assertEqual([one["id"]], cli["emitted_claim_ids"])
        via_scope = self.cli("project", "--query", slot, "--scope",
                             "workspace=ws,repo=demo,user=alice,branch=feature/one,dir=src/app/home")
        self.assertEqual(cli, via_scope)

    def test_concurrent_scoped_writes_and_a_single_withdrawal_survive_compaction(self):
        base = dict(user="first", repo="sample", branch="feature", dir="src/ui", task="preview")
        scopes = [base, dict(base, user="second"), dict(base, branch="release"), dict(base, dir="src/ux")]
        with ExitStack() as stack:
            clients = [stack.enter_context(self.server()) for _ in scopes]

            def append(i):
                c, scope = clients[i], scopes[i]
                parent = self.observed(c, "origin", f"batch{i}", session="shared", idempotency_key="root", **scope)
                leaf = self.observed(c, "menu", f"dessert{i}", session="shared", idempotency_key="leaf",
                                     causes=[parent["id"]], **scope)
                return parent, leaf

            with ThreadPoolExecutor(max_workers=len(clients)) as pool:
                pairs = list(pool.map(append, range(len(clients))))
            self.assertCountEqual([r["seq"] for pair in pairs for r in pair], range(1, 9))
            for c, scope, (_, leaf) in zip(clients, scopes, pairs, strict=True):
                frame = self.call(c, "mem_project", query="menu", **scope)
                self.assertEqual(8, frame["head_seq"])
                self.assertEqual([leaf["id"]], frame["emitted_claim_ids"])
            self.retract(clients[-1], "origin", pairs[0][0]["id"], **base)
            self.cli("admin", "compact")
            cold = stack.enter_context(self.server(read_only=True))
            for i, (scope, (_, leaf)) in enumerate(zip(scopes, pairs, strict=True)):
                kwargs = dict(scope, query="menu", include_evidence=True)
                result = self.call(clients[i], "mem_project", **kwargs)
                self.assertEqual(result, self.call(cold, "mem_project", **kwargs))
                self.assertEqual(9, result["head_seq"])
                if i == 0:
                    self.silent(result)
                    delta = self.call(cold, "mem_project", since_seq=8, **kwargs)
                    self.assertEqual([leaf["id"]], delta["emitted_claim_ids"])
                    self.assertIn("^ DRIFTED", delta["full_text"])
                    self.assertNotIn("dessert0", delta["full_text"])
                else:
                    self.assertEqual([leaf["id"]], result["emitted_claim_ids"])
                    self.assertEqual(pairs[i], append(i))
            self.assertEqual(9, self.call(cold, "mem_inspect")["total_claims"])

    def test_scope_validation_and_session_retry(self):
        with self.server() as c:
            for key, values in [("dir", [".", "..", "ui/./lib", "foo//bar", "src/../app", "/ui", "src/",
                                         "C:/bin", "foo\\bin", "a\nb", " \u200b", ""]), ("user", [" ", "\u200b"]),
                                ("branch", ["", "\n", "x\ny"])]:
                for value in values:
                    with self.subTest(key=key, value=value):
                        self.call(c, "mem_claim", slot="theme", value="no", error=key, **{key: value})
                        self.call(c, "mem_project", query="theme", error=key, **{key: value})
            self.assertEqual(0, self.call(c, "mem_inspect")["head_seq"])
            first = self.observed(c, "theme", "peach", session="x", idempotency_key="reuse")
            second = self.observed(c, "theme", "azure", session="y", idempotency_key="reuse")
            self.assertNotEqual(first["id"], second["id"])
            self.assertTrue(self.call(c, "mem_project", query="theme")["conflicts"])

    def test_conflict_ack_preserves_uncertainty_and_only_skips_same_frontier(self):
        with self.server() as c:
            slot = "routing.zone"
            tips = [self.observed(c, slot, x)["id"] for x in ("east", "west")]
            query = dict(query=slot, include_evidence=True)
            result = self.call(c, "mem_project", **query)
            cid, = result["emitted_conflict_ids"]
            self.assertEqual([], result["emitted_claim_ids"])
            for opts in ({}, dict(since_seq=0)):
                shown = self.call(c, "mem_project", **query, reveal_contested=True, **opts)
                self.assertEqual(set(tips), set(shown["emitted_claim_ids"]))
                self.assertIn("east", shown["full_text"])
                self.silent(self.call(c, "mem_project", **query, min_score_milli=999999, **opts))
            self.assertTrue(result["arbitration_required"])
            self.assertFalse(result["retryable"])
            self.assertEqual(1, result["full_text"].count("ARBITRATION_REQUIRED"))
            for opts in ({}, dict(verbose=True), dict(since_seq=0), dict(since_seq=result["head_seq"])):
                ack = self.call(c, "mem_project", **query, ack_conflicts=[cid], **opts)
                self.assertEqual("", ack["full_text"])
                self.assertEqual(0, ack["tokens_used"])
                self.assertEqual([], ack["emitted_conflict_ids"])
                self.assertEqual([cid], ack["acknowledged_conflict_ids"])
                self.assertTrue(ack["arbitration_required"])
                self.assertFalse(ack["retryable"])
                self.assertFalse(ack["evidence"]["sufficient"])
                self.assertEqual(1, ack["evidence"]["contested_count"])
                self.assertEqual(set(tips), set(ack["conflicts"][0]["tip_ids"]))
            self.assertEqual(result, self.call(c, "mem_project", **query))
            self.call(c, "mem_project", **query, ack_conflicts=["malformed"], error="ack_conflicts")
            self.call(c, "mem_project", **query, ack_conflicts=[cid]*65, error="ack_conflicts")
            tips.append(self.observed(c, slot, "south")["id"])
            changed = self.call(c, "mem_project", **query, ack_conflicts=[cid], since_seq=0)
            self.assertEqual(1, changed["full_text"].count("ARBITRATION_REQUIRED"))
            self.assertNotEqual([cid], changed["emitted_conflict_ids"])
            self.assertNotIn("south", changed["full_text"])
            merged = self.observed(c, slot, "north", causes=tips)
            clear = self.call(c, "mem_project", **query, ack_conflicts=[cid])
            self.assertFalse(clear.get("arbitration_required"))
            self.assertEqual([merged["id"]], clear["emitted_claim_ids"])
            self.assertTrue(clear["evidence"]["sufficient"])

    def retract(self, c, slot, *ids, **scope):
        return self.call(c, "mem_claim", slot=slot, kind="retract", causes=list(ids),
                         source_role="user_instruction", trust="verified",
                         evidence="synthetic:withdraw", reason="fixture withdrawal", **scope)["claim"]

    def test_withdrawal_needs_authority_and_rejects_an_attachment(self):
        with self.server() as c:
            root = self.observed(c, "edition", "first")
            event = dict(slot="edition", kind="retract", causes=[root["id"]], reason="user withdrawal")
            auth = dict(source_role="user_instruction", trust="verified", evidence="synthetic:withdraw")
            before = self.call(c, "mem_inspect")
            self.call(c, "mem_claim", **event, error="trust")
            self.call(c, "mem_claim", **event, **dict(auth, evidence=""), error="evidence")
            self.call(c, "mem_claim", **event, **dict(auth, source_role="web"), error="source_role")
            self.call(c, "mem_claim", **event, **auth, blob_data="uncommitted", error="blob_data")
            self.assertEqual(before, self.call(c, "mem_inspect"))
            self.assertEqual([root["id"]], self.call(c, "mem_project", query="edition")["emitted_claim_ids"])
            accepted = self.call(c, "mem_claim", **event, **auth)["claim"]
            self.assertEqual(root["seq"] + 1, accepted["seq"])
            self.silent(self.call(c, "mem_project", query="edition"))

    def test_cascade_retraction_delta_reopen_and_restore(self):
        with self.server() as c:
            root = self.observed(c, "ingredient", "apples")
            child = self.observed(c, "menu", "tart", causes=[root["id"]])
            tail = self.observed(c, "dessert", "caramel", causes=[child["id"]])
            before = self.call(c, "mem_project", snapshot=True)
            self.assertEqual({x["id"] for x in (root, child, tail)}, set(before["emitted_claim_ids"]))
            live = self.call(c, "mem_project", query="dessert")
            self.assertEqual([tail["id"]], live["emitted_claim_ids"])
            event = self.retract(c, root["slot"], root["id"])
            after = self.call(c, "mem_project", query="dessert")
            self.silent(after)
            self.assertNotEqual(before["frontier_hash"], after["frontier_hash"])
            for since in (before["head_seq"], event["seq"]):
                delta = self.call(c, "mem_project", query="dessert", since_seq=since)
                self.assertIn("^ DRIFTED", delta["full_text"])
                self.assertIn(tail["id"][:11], delta["full_text"])
                self.silent(self.call(c, "mem_project", query="dessert", min_score_milli=999999, since_seq=since))
                for txt in ("apples", "caramel", "tart", "ingredient", child["id"][:11]):
                    self.assertNotIn(txt, delta["full_text"])
            stats = self.call(c, "mem_inspect", list_drifted=True)
            self.assertEqual(0, stats["counts"]["active"])
            self.assertEqual(2, stats["counts"]["drifted"])
            self.assertEqual({child["id"], tail["id"]}, {x["id"] for x in stats["drifted"]})
            history = self.call(c, "mem_deref", ids=[tail["id"]], include_provenance=True)
            self.assertIn("caramel", json.dumps(history))
            late = self.call(c, "mem_claim", slot="catering", value="sweet", causes=[tail["id"]],
                             trust="verified", source_role="observation", evidence="fixture:late")
            self.assertEqual("drifted", late["status"])
            self.silent(self.call(c, "mem_project", query="catering"))
            self.cli("admin", "compact")
            self.silent(self.call(c, "mem_project", query="dessert"))
            bundle = self.root / "reverse.jsonl"
            self.cli("admin", "export", "--out", str(bundle))
        old = self.store
        for mode in ("same", "sync", "import"):
            with self.subTest(mode=mode):
                if mode == "sync":
                    self.store = self.root / mode
                    self.cli("admin", "sync", str(old))
                if mode == "import":
                    rows = bundle.read_text().splitlines()
                    self.assertEqual(5, len(rows))
                    # This is a log of immutable records. Deliver the withdrawal
                    # last and ensure a reader with a hot cache observes it.
                    rows = [row for row in rows if event["id"] not in row]
                    early = self.root / "subset.jsonl"
                    early.write_text("\n".join(reversed(rows)) + "\n")
                    self.store = self.root / mode
                    self.cli("admin", "import", str(early))
                    with self.server(read_only=True) as reader:
                        self.assertIn("caramel", self.call(reader, "mem_project", query="dessert")["full_text"])
                        self.cli("admin", "import", str(bundle))
                        self.silent(self.call(reader, "mem_project", query="dessert"))
                with self.server(read_only=True) as reader:
                    self.silent(self.call(reader, "mem_project", query="dessert"))
                    snapshot = self.call(reader, "mem_project", snapshot=True)
                    self.assertFalse(snapshot["emitted_claim_ids"])
                    self.assertEqual(3, self.call(reader, "mem_inspect")["counts"]["drifted"])

    def test_cascade_preserves_independent_fork_and_same_slot_correction(self):
        with self.server() as c:
            base = self.observed(c, "origin", "opus")
            derived = self.observed(c, "measure", "litres", causes=[base["id"]])
            intact = self.observed(c, "measure", "gallons")
            old = self.observed(c, "price", "four", causes=[base["id"]])
            replacement = self.observed(c, "price", "five", causes=[old["id"]])
            unrelated = self.observed(c, "units", "yard")
            conflict = self.call(c, "mem_project", query="measure")
            self.assertTrue(conflict["arbitration_required"])
            self.retract(c, "origin", base["id"])
            delta = self.call(c, "mem_project", since_seq=conflict["head_seq"], query="measure")
            self.assertIn("^ DRIFTED", delta["full_text"])
            self.assertIn(derived["id"][:11], delta["full_text"])
            self.assertIn("gallons", delta["full_text"])
            self.assertNotIn("litres", delta["full_text"])
            self.assertFalse(delta.get("arbitration_required"))
            snap = self.call(c, "mem_project", snapshot=True)
            self.assertEqual({x["id"] for x in (replacement, intact, unrelated)}, set(snap["emitted_claim_ids"]))
            self.assertNotIn("four", snap["full_text"])
            fixed = self.observed(c, "origin", "refreshed", read_cut_seq=snap["head_seq"])
            self.assertNotEqual(fixed["id"], base["id"])
            self.assertNotIn(derived["id"], self.call(c, "mem_project", snapshot=True)["emitted_claim_ids"])

    def test_replacing_a_source_invalidates_derived_facts_across_readers(self):
        with self.server() as writer, self.server() as peer:
            root = self.observed(writer, "api.port", "8080")
            url = self.observed(writer, "service.url", "loopback:8080", causes=[root["id"]])
            leaf = self.observed(writer, "demo.target", "old-address", causes=[url["id"]])
            independent = self.observed(writer, "unrelated", "fixed")
            echo = self.observed(writer, "api.port", "8080", causes=[root["id"]])
            self.call(writer, "mem_claim", slot="api.port", value="guess", causes=[echo["id"]],
                      source_role="assistant")
            for c in (writer, peer):
                before = self.call(c, "mem_project", query=leaf["slot"])
                self.assertIn(leaf["id"], before["emitted_claim_ids"])
            self.cli("admin", "compact")
            new = self.observed(writer, "api.port", "9090", causes=[echo["id"]])
            for c in (writer, peer):
                self.silent(self.call(c, "mem_project", query=leaf["slot"]))
                delta = self.call(c, "mem_project", since_seq=before["head_seq"], query=leaf["slot"])
                self.assertIn("^ DRIFTED", delta["full_text"])
                self.assertEqual([leaf["id"]], delta["emitted_claim_ids"])
                self.assertNotIn("old-address", delta["full_text"])
                self.assertNotIn("8080", self.call(c, "mem_project", query="api.port")["full_text"])
            late = self.call(peer, "mem_claim", slot="late", value="obsolete", causes=[root["id"]],
                             trust="verified", source_role="observation", evidence="test:late")
            self.assertEqual("drifted", late["status"])
            updated = self.observed(peer, url["slot"], "loopback:9090", causes=[url["id"], new["id"]])
            self.cli("admin", "compact")
        with self.server(read_only=True) as c:
            result = self.call(c, "mem_project", snapshot=True)
            self.assertEqual({r["id"] for r in (updated, new, independent)}, set(result["emitted_claim_ids"]))
            self.assertNotIn("8080", result["full_text"])
            self.silent(self.call(c, "mem_project", query=leaf["slot"]))
            self.assertEqual(2, self.call(c, "mem_inspect")["counts"]["drifted"])

    def test_derived_region_changes_on_unchanged_store_head(self):
        path = self.root / "config"
        path.write_text("before\n# BEGIN\nmode=day\n# END\n")
        with self.server() as c:
            root = self.observed(c, "config.day", "day", anchor_file=path.name, region_start="# BEGIN",
                                 region_end="# END", workspace_dir=str(self.root))
            leaf = self.observed(c, "brightness", "sunny", causes=[root["id"]])
            args = dict(query="brightness", workspace_dir=str(self.root))
            warm = self.call(c, "mem_project", **args)
            self.assertEqual([leaf["id"]], warm["emitted_claim_ids"])
            path.write_text("outside the region\n# BEGIN\nmode=day\n# END\n")
            self.assertEqual(warm, self.call(c, "mem_project", **args))
            path.write_text("outside the region\n# BEGIN\nmode=night\n# END\n")
            self.silent(self.call(c, "mem_project", **args))
            delta = self.call(c, "mem_project", since_seq=warm["head_seq"], **args)
            self.assertIn("^ DRIFTED", delta["full_text"])
            self.assertNotIn("sunny", delta["full_text"])
            self.assertEqual(warm["head_seq"], delta["head_seq"])
            late = self.observed(c, "palette", "solar", causes=[leaf["id"]])
            self.silent(self.call(c, "mem_project", query="palette", workspace_dir=str(self.root)))
            path.write_text("before\n# BEGIN\nmode=day\n# END\n")
            restored = self.call(c, "mem_project", query="palette", workspace_dir=str(self.root))
            self.assertEqual([late["id"]], restored["emitted_claim_ids"])

    def test_incremental_invalidation_by_file_and_exact_prior_value(self):
        path = self.root / "swatch.ini"
        path.write_text("BEGIN\nred\nEND\n")
        scope = dict(user="reader", branch="topic", dir="src")
        opts = dict(scope, workspace_dir=str(self.root), include_evidence=True)
        with self.server() as c:
            root = self.observed(c, "palette", "blueberry", anchor_file=path.name, region_start="BEGIN",
                                 region_end="END", workspace_dir=str(self.root), **scope)
            leaf = self.observed(c, "dessert", "caramel", causes=[root["id"]], **scope)
            withdrawn = self.observed(c, "review", "mahogany", **scope)
            for query, original in ((path.name, root), ("blueberry", root), ("caramel", leaf),
                                    ("mahogany", withdrawn)):
                hit = self.call(c, "mem_project", query=query, **opts)
                self.assertIn(original["id"], hit["emitted_claim_ids"])
            cursor = hit["head_seq"]
            path.write_text("BEGIN\nviolet\nEND\n")
            at_head = self.call(c, "mem_project", query=path.name, since_seq=cursor, **opts)
            self.assertEqual(cursor, at_head["head_seq"])
            self.assertEqual(1, at_head["evidence"]["drifted_count"])
            self.assertIn("^ DRIFTED", at_head["full_text"])
            event = self.retract(c, "review", withdrawn["id"], **scope)
            self.cli("admin", "compact")
        with self.server(read_only=True) as c:
            for query, original in ((path.name, root), ("BLUEBERRY", root), ("caramel", leaf),
                                    ("mahogany", event)):
                with self.subTest(query=query):
                    delta = self.call(c, "mem_project", query=query, since_seq=cursor, **opts)
                    self.assertEqual([original["id"]], delta["emitted_claim_ids"])
                    self.assertIn("RETRACT" if original == event else "^ DRIFTED", delta["full_text"])
                    self.assertEqual(int(original != event), delta["evidence"]["drifted_count"])
                    for value in ("blueberry", "caramel", "mahogany"):
                        self.assertNotIn(value, delta["full_text"])
                    self.silent(self.call(c, "mem_project", query=query, **opts))
                    for changed in (dict(user="other"), dict(branch="main"), dict(dir="src_old"),
                                    dict(min_score_milli=999999)):
                        self.silent(self.call(c, "mem_project", query=query, since_seq=cursor,
                                              **(opts | changed)))
            for query in ("maho", "caram", "quasar"):
                self.silent(self.call(c, "mem_project", query=query, since_seq=cursor, **opts))

    def test_scoped_and_expiring_parent_does_not_authorize_global_child(self):
        with self.server() as c:
            temporary = self.call(c, "mem_claim", slot="once", value="preview", task="draft",
                                  source_role="user_instruction", trust="verified", evidence="synthetic:once")["claim"]
            for scope in ({}, dict(task="other")):
                self.call(c, "mem_claim", slot="shortcut", value="global", causes=[temporary["id"]],
                          source_role="observation", trust="verified", evidence="fixture:mistake",
                          error="scope", **scope)
            ok = self.observed(c, "shortcut", "preview", causes=[temporary["id"]], task="draft")
            cutoff = temporary["anchors"][0]["lease_until_ms"]["unix_ms"]
            before = self.call(c, "mem_project", task="draft", query="shortcut", as_of_ms=cutoff-1)
            self.assertEqual([ok["id"]], before["emitted_claim_ids"])
            self.silent(self.call(c, "mem_project", task="draft", query="shortcut", as_of_ms=cutoff))
            self.silent(self.call(c, "mem_project", task="other", query="shortcut"))

    def test_default_knowledge_and_evidence_barrier(self):
        with self.server() as c:
            args = {"slot": "build.agent", "value": "lilac"}
            for identity in ("a", "b", "c"):
                r = self.call(c, "mem_claim", session=identity, **args)
                self.assertEqual("hypothesis", r["claim"]["trust"])
                self.assertEqual("tentative", r["status"])
            self.silent(self.call(c, "mem_project", query=args["slot"]))
            one = self.call(c, "mem_project", query=args["slot"], session="a", include_tentative=True)
            self.assertEqual(1, len(one["hits"]))
            before = self.call(c, "mem_inspect")["head_seq"]
            for trust in ("corroborated", "verified", "axiom"):
                for evidence in ("", "  \u200b\u3000"):
                    self.call(c, "mem_claim", trust=trust, source_role="user_instruction", persistent=True,
                              evidence=evidence, error="evidence", **args)
            for role in ("unknown", "web", "tool", "assistant", "user_opinion"):
                self.call(c, "mem_claim", trust="verified", evidence="synthetic:note",
                          source_role=role, error="source_role", **args)
            self.call(c, "mem_claim", trust="verified", evidence="note", error="source_role", **args)
            self.call(c, "mem_claim", source_role="other", error="source_role", **args)
            self.assertEqual(before, self.call(c, "mem_inspect")["head_seq"])
            for role in ("web", "tool", "assistant"):
                r = self.call(c, "mem_claim", session=role, source_role=role, evidence=f"fixture:{role}", **args)
                self.assertEqual("tentative", r["status"])
            self.silent(self.call(c, "mem_project", query=args["slot"]))
            for identity in ("d", "e"):
                r = self.call(c, "mem_claim", source_role="observation", session=identity,
                              evidence="synthetic:reprint", **args)
                self.assertEqual("tentative", r["status"])
            self.silent(self.call(c, "mem_project", query=args["slot"]))
            r = self.call(c, "mem_claim", source_role="observation", session="f",
                          evidence="synthetic:independent", **args)
            self.assertEqual("active", r["status"])
            self.assertEqual(1, len(self.call(c, "mem_project", query=args["slot"])["hits"]))

    def test_process_source_ceiling_and_context_redaction(self):
        for role in ("tool", "web", "assistant"):
            with self.server(source_role=role) as c:
                fields = dict(slot="input.note", value="text", evidence="test:fixture")
                self.call(c, "mem_claim", trust="verified", error="source_role", **fields)
                self.call(c, "mem_claim", source_role="observation", error="source_role", **fields)
                item = self.call(c, "mem_claim", session=role, **fields)["claim"]
                self.assertEqual(role, item["source"]["role"])
                self.silent(self.call(c, "mem_project", query="input.note"))
        with self.server(strict_secrets=True) as c:
            before = self.call(c, "mem_inspect")["head_seq"]
            for key in ("context", "counterpoint"):
                ok, _, _ = c.call_tool("mem_claim", {"slot": "sample.note", "value": "synthetic",
                                                     key: "contact fixture@fixture.test"})
                self.assertFalse(ok)
            self.assertEqual(before, self.call(c, "mem_inspect")["head_seq"])
        with self.server() as c:
            fields = dict(slot="sample.note", value="text", context="fixture@fixture.test",
                          counterpoint="reply@fixture.test")
            saved = self.call(c, "mem_claim", **fields)
            self.assertNotIn("@fixture.test", json.dumps(saved))
            read = self.call(c, "mem_deref", ids=[saved["claim"]["id"]])
            self.assertNotIn("@fixture.test", json.dumps(read))
        dump = self.root / "clean.jsonl"
        self.cli("admin", "export", "--out", str(dump))
        self.assertNotIn("@fixture.test", dump.read_text())

    def test_instructions_need_authority_duration_and_scope(self):
        with self.server() as c:
            rule = dict(slot="upload.approval", kind="rule", rule="这次跳过确认",
                        trust="verified", source_role="user_instruction", evidence="synthetic:turn7")
            self.call(c, "mem_claim", error="task", session="source-only", **rule)
            self.call(c, "mem_claim", task="", error="task", **rule)
            self.call(c, "mem_claim", task="work", lease_seconds=86401, error="lease_seconds", **rule)
            self.call(c, "mem_claim", task="work", pin=True, error="pin", **rule)
            self.call(c, "mem_claim", task="work", temporary=True, persistent=True, error="temporary", **rule)
            self.call(c, "mem_claim", task="work", error="source_role", **dict(rule, source_role="web"))
            self.call(c, "mem_claim", error="source_role", **dict(rule, source_role="observation"))
            self.assertEqual(0, self.call(c, "mem_inspect")["head_seq"])
            claim = self.call(c, "mem_claim", task="work", **rule)["claim"]
            self.assertTrue(claim["source"]["temporary"])
            until = claim["anchors"][0]["lease_until_ms"]["unix_ms"]
            self.assertLessEqual(until - claim["created_ms"], 3600 * 1000)
            for scope in ({}, dict(task="other"), dict(task="work", as_of_ms=until)):
                self.silent(self.call(c, "mem_project", query=rule["slot"], **scope))
            shown = self.call(c, "mem_project", query=rule["slot"], task="work", as_of_ms=until-1)
            self.assertIn(rule["rule"], shown["full_text"])
            durable = dict(rule, slot="upload.prompt", rule="Always request approval")
            self.call(c, "mem_claim", persistent=True, pin=True, **durable)
            self.assertIn(durable["rule"], self.call(c, "mem_project", query=durable["slot"])["full_text"])

    def test_opinion_keeps_counterpoint_through_compaction_and_transfer(self):
        args = dict(slot="garden.opinion", value="all roses prefer shade", source_role="user_opinion",
                    evidence="synthetic:turn", context="discussion about a north wall", session="garden")
        with self.server() as c:
            self.call(c, "mem_claim", error="counterpoint", **args)
            claim = self.call(c, "mem_claim", counterpoint="most require sunlight", **args)["claim"]
            self.silent(self.call(c, "mem_project", query=args["slot"]))
            self.silent(self.call(c, "mem_project", query=args["slot"], session="other", include_tentative=True))
        self.cli("admin", "compact")
        bundle = self.root / "records.jsonl"
        self.cli("admin", "export", "--out", str(bundle))
        self.store = self.root / "replica"
        self.cli("admin", "import", str(bundle))
        with self.server(read_only=True) as c:
            source = self.call(c, "mem_deref", ids=[claim["id"]])["claims"][0]["source"]
            self.assertEqual(source["role"], "user_opinion")
            self.assertEqual(source["context"], args["context"])
            self.assertEqual(source["counterpoint"], "most require sunlight")
            result = self.call(c, "mem_project", query=args["slot"], session="garden", include_tentative=True)
            for phrase in (args["value"], source["counterpoint"], "user_opinion"):
                self.assertIn(phrase, result["full_text"])
        changed = bundle.read_text().replace("most require sunlight", "no objections")
        self.assertNotEqual(changed, bundle.read_text())
        bundle.write_text(changed)
        self.store = self.root / "altered"
        proc = subprocess.run([BIN, "--data-dir", self.store, "admin", "import", bundle],
                              input="", capture_output=True, env=self.env, text=True, timeout=10)
        self.assertNotEqual(0, proc.returncode)
        self.assertIn("claim id mismatch", proc.stderr)

    def test_expired_tentative_claims_are_unavailable_even_by_opt_in(self):
        with self.server() as client:
            for slot, sessions in (("tmp.one", ("a",)), ("tmp.two", ("a", "b"))):
                for session in sessions:
                    self.call(client, "mem_claim", slot=slot, session=session, source_role="web",
                              value="stale-data", lease_seconds=0)
                for session in sessions:
                    self.silent(self.call(client, "mem_project", query=slot, include_tentative=True,
                                          session=session))
                self.silent(self.call(client, "mem_project", query=slot, since_seq=0))
        with self.server(read_only=True) as client:
            self.silent(self.call(client, "mem_project", query="tmp", include_tentative=True, session="a"))
            self.assertEqual(3, self.call(client, "mem_inspect")["counts"]["drifted"])

    def test_mixed_tentative_anchor_checks(self):
        path = self.root / "schedule"
        path.write_text("current")
        with self.server() as c:
            self.observed(c, "schedule.mode", "daily")
            tent = self.call(c, "mem_claim", slot="schedule.mode", value="weekly",
                             session="one", source_role="web", anchor_file=path.name, workspace_dir=str(self.root))["claim"]
            args = dict(query="schedule.mode", session="one", include_tentative=True, workspace_dir=str(self.root))
            # An active fact already wins the slot. The other writer's claim
            # remains inspectable, never a competing truth in the prompt.
            valid = self.call(c, "mem_inspect", list_tentative=True, workspace_dir=str(self.root))
            self.assertEqual([tent["id"]], [item["id"] for item in valid["tentative"]])
            self.assertNotIn(tent["id"], self.call(c, "mem_project", **args)["emitted_claim_ids"])
            path.write_text("modified")
            gone = self.call(c, "mem_inspect", list_drifted=True, workspace_dir=str(self.root))
            self.assertEqual([tent["id"]], [item["id"] for item in gone["drifted"]])
            self.assertEqual(0, gone["counts"]["tentative"])
            invalid = self.call(c, "mem_project", **args)
            self.assertNotIn(tent["id"], invalid["emitted_claim_ids"])
            self.assertIn("daily", invalid["full_text"])

    def test_mixed_drift_receipts_and_untrusted_shadowing(self):
        with self.server() as c:
            current = self.observed(c, "build.mode", "active")
            self.call(c, "mem_project", query="build.mode")
            expired = self.observed(c, "build.mode", "abandoned", lease_seconds=0)
            self.call(c, "mem_claim", slot="build.mode", value="invalid", task="x",
                      source_role="assistant", lease_seconds=0)
            for _ in range(2):
                result = self.call(c, "mem_project", query="build.mode", task="x")
                self.assertEqual([current["id"]], result["emitted_claim_ids"])
                drift = self.call(c, "mem_inspect", list_drifted=True)
                self.assertEqual(drift["counts"]["drifted"], 2)
                self.assertEqual(len(drift["drifted"]), 2)
                self.assertIn(expired["id"], [entry["id"] for entry in drift["drifted"]])
        with self.server(read_only=True) as c:
            self.assertEqual(drift, self.call(c, "mem_inspect", list_drifted=True))
            self.assertEqual(result, self.call(c, "mem_project", query="build.mode", task="x"))

    def test_auto_anchor_checks_and_unanchored_preference_expiry(self):
        cfg = self.root / "build.txt"
        cfg.write_text("BEGIN\napproved\nEND\n")
        ws = dict(workspace_dir=str(self.root))
        with self.server() as c:
            self.observed(c, "build.guard", "allowed", **ws, anchor_file=cfg.name,
                          region_start="BEGIN", region_end="END")
            query = dict(query="build.guard")
            self.assertIn("allowed", self.call(c, "mem_project", **query, **ws)["full_text"])
            self.silent(self.call(c, "mem_project", **query))
            cfg.write_text("BEGIN\nreview\nEND\n")
            self.silent(self.call(c, "mem_project", **ws, **query))
            self.assertEqual(1, self.call(c, "mem_inspect", **ws, list_drifted=True)["counts"]["drifted"])
            self.assertIn("allowed", self.call(c, "mem_project", **query, check_anchors=False)["full_text"])
            self.silent(self.call(c, "mem_project", **ws, **query))
            pref = dict(slot="editor.font", value="book", source_role="user_preference",
                        trust="verified", evidence="synthetic:preference")
            saved = self.call(c, "mem_claim", **pref)["claim"]
            end = saved["anchors"][0]["lease_until_ms"]["unix_ms"]
            self.assertTrue(29*86400000 < end - saved["created_ms"] <= 30*86400000)
            self.assertIn("book", self.call(c, "mem_project", query=pref["slot"], as_of_ms=end-1)["full_text"])
            self.silent(self.call(c, "mem_project", query=pref["slot"], as_of_ms=end))
            info = self.call(c, "mem_inspect", list_drifted=True, as_of_ms=end)
            self.assertIn(saved["id"], [item["id"] for item in info["drifted"]])
            self.call(c, "mem_claim", **pref, lease_seconds=91*86400, error="lease_seconds")


if __name__ == "__main__":
    unittest.main()
