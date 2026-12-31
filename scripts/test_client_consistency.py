"""Exercise real CLI and stdio processes sharing only a private, synthetic store."""

from concurrent.futures import ThreadPoolExecutor
import base64
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile
from threading import Barrier
import unittest

from scripts.memory_eval.eval_mcp_tool_calling import McpStdioClient, sanitized_env

ROOT = Path(__file__).resolve().parents[1]
BIN = str(Path(os.environ.get("NORMA_BIN", ROOT / "target/release/norma")).resolve())
LEGACY = ROOT / "scripts/fixtures/legacy"
SLOT = "svc:api.port"
QUERY = "svc:api port"


def fingerprint(directory):
    """Include the directory itself so even creating then removing a file is visible."""
    return {
        p.name: (p.stat().st_mode, p.stat().st_mtime_ns, p.read_bytes() if p.is_file() else None)
        for p in [directory, *directory.iterdir()]
    }


class ClientConsistency(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.store = Path(tmp.name) / "store"
        self.store.mkdir(mode=0o700)
        self.env = sanitized_env(tmp.name)

    def mcp(self, *, read_only=False, strict_secrets=False):
        return McpStdioClient(BIN, str(self.store), self.env, 10, read_only=read_only, strict_secrets=strict_secrets)

    def cli(self, *args, store=None, error=None, cwd=None):
        proc = subprocess.run(
            [BIN, "--data-dir", store or self.store, *args, "--json"], env=self.env, cwd=cwd, input="",
            capture_output=True, text=True, timeout=10,
        )
        if error is not None:
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(error, proc.stderr)
            return
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)

    def call(self, client, name, *, error=None, **args):
        # These fixtures describe observed facts, except for explicit E0 inputs.
        # The default, untrusted wire requests are covered by test_memory_policy.
        if name == "mem_claim" and args.get("trust") != "hypothesis":
            args.setdefault("trust", "verified")
            args.setdefault("evidence", "test:fixture")
            if args.get("kind") in ("rule", "procedure"):
                args.setdefault("source_role", "user_instruction")
                args.setdefault("persistent", True)
            else:
                args.setdefault("source_role", "observation")
        ok, payload, message = client.call_tool(name, {"space": "default", **args})
        if error is not None:
            self.assertFalse(ok)
            self.assertIn(error, message)
            return
        self.assertTrue(ok, message)
        return payload

    def claim(self, value, *extra, **kwargs):
        return self.cli("claim", "--slot", SLOT, "--value", value, *extra, **kwargs)

    def project(self, client):
        return self.call(client, "mem_project", query=QUERY, max_tokens=256)

    def test_short_write_then_smaller_retry_on_same_mcp_process_survives_reopen(self):
        # Constrain only the disposable child. This forces real partial writes
        # without needing to exhaust free space or change the parent's limits.
        launcher = self.store.parent / "limited-norma"
        launcher.write_text(
            f"#!{sys.executable}\n"
            "import os, resource, signal, sys\n"
            "signal.signal(signal.SIGXFSZ, signal.SIG_IGN)\n"
            "resource.setrlimit(resource.RLIMIT_FSIZE, (2048, 2048))\n"
            f"os.execv({BIN!r}, [{BIN!r}, *sys.argv[1:]])\n"
        )
        launcher.chmod(0o700)
        rng = random.Random(0)
        data = " ".join(f"item {i} group {rng.randrange(1000)}" for i in range(1200))
        for kind, large, small in (
            ("log", dict(value="large", evidence="NLOG" * 1000), dict(value="ok")),
            ("blob", dict(kind="blob", blob_data=data, hint="data"),
             dict(kind="blob", blob_data="ok", hint="data")),
        ):
            with self.subTest(kind=kind):
                store = self.store.parent / kind
                self.claim("seed", store=store)
                self.cli("admin", "compact", store=store)
                with McpStdioClient(str(launcher), str(store), self.env, 10) as client:
                    self.call(client, "mem_claim", slot="doc", **large, error="write-at")
                    saved = self.call(client, "mem_claim", slot="doc", **small)["claim"]
                    self.assertEqual(saved["seq"], 2)
                report = self.cli("inspect", "--doctor", store=store)
                self.assertTrue(report["healthy"])
                self.assertFalse(report["had_torn_tail"])
                self.assertEqual(report["head_seq"], 2)
                self.assertEqual(self.cli("deref", saved["id"], store=store)["claims"][0]["id"], saved["id"])
                if kind == "blob":
                    self.assertEqual(self.cli("deref", saved["blobs"][0], store=store)["blobs"][0]["text_utf8"], "ok")

    def test_relative_nested_workspace_anchors_track_file_and_region_changes(self):
        base = self.store.parent
        ws = base / "ws"
        nested = ws / "sub" / "config"
        nested.parent.mkdir(parents=True)
        nested.write_text("BEGIN\nfirst\nEND\n")
        for suffix, flags in (("file", ()), ("region", ("--region-start", "BEGIN", "--region-end", "END"))):
            self.cli("claim", "--slot", f"config.{suffix}", "--value", "ok", "--workspace-dir", "ws",
                     "--anchor-file", "sub/config", *flags, cwd=base)
        for content, expected in (("BEGIN\nfirst\nEND\n", 2), ("BEGIN\nfirst\nEND\nextra", 1),
                                  ("BEGIN\nsecond\nEND\n", 0)):
            nested.write_text(content)
            for workspace in ("ws", "./ws", ws):
                args = ("--workspace-dir", workspace, "--check-anchors")
                counts = self.cli("inspect", *args, cwd=base)["counts"]
                self.assertEqual((counts["active"], counts["drifted"]), (expected, 2 - expected))
                result = self.cli("project", "--query", "config", *args, cwd=base)
                self.assertEqual(len(result["hits"]), expected)

    def test_invalid_claim_inputs_leave_a_new_store_absent(self):
        out = self.store.parent / "unused"
        for flags, reason in ((("--kind", "invalid"), "invalid --kind"),
                              (("--kind", "fact"), "requires --value"),
                              (("--value", "v", "--region-end", "END"), "region-start")):
            self.cli("claim", "--slot", "doc", *flags, store=out, error=reason)
            self.assertFalse(out.exists())
        with self.mcp() as client:
            for args in (dict(anchor_file="config", anchor_digest="a" * 64),
                         dict(anchor_file="../outside", workspace_dir=str(self.store.parent), anchor_digest="a" * 64),
                         dict(region_end="END"), dict(anchor_digest="a" * 64),
                         dict(kind="blob", blob_data="body"),
                         dict(anchor_file="config", workspace_dir=str(self.store.parent), anchor_digest="a" * 64,
                              region_start="a\0b", region_end="c"),
                         dict(anchor_file="config", workspace_dir=str(self.store.parent), anchor_digest="a" * 64,
                              region_start="a", region_end="b\0c")):
                ok, _, _ = client.call_tool("mem_claim", dict(slot="doc", value="v", **args))
                self.assertFalse(ok)
            self.assertEqual(self.project(client)["head_seq"], 0)
            accepted = self.call(client, "mem_claim", slot="doc", value="v", workspace_dir=str(self.store.parent),
                                 anchor_file="absent", anchor_digest="a" * 64)
            self.assertEqual(accepted["claim"]["seq"], 1)

    def test_latest_read_cut_uses_folded_tips_including_transitive_dominance(self):
        for case in ("tentative", "expired", "bridge", "retracted"):
            with self.subTest(case=case):
                args = ("--space", case)
                current = self.claim("active", *args)["claim"]
                if case == "tentative":
                    self.claim("idea", *args, "--trust", "hypothesis")
                elif case == "expired":
                    self.claim("expired", *args, "--lease-seconds", "0")
                elif case == "bridge":
                    parent = self.cli("claim", "--slot", "other", "--value", "bridge",
                                      *args, "--causes", current["id"])["claim"]
                    current = self.claim("updated", *args, "--causes", parent["id"])["claim"]
                else:
                    current = self.cli("claim", "--slot", SLOT, "--kind", "retract",
                                       *args, "--causes", current["id"])["claim"]
                with self.mcp() as client:
                    head = self.call(client, "mem_project", space=case, query=QUERY)["head_seq"]
                    saved = self.call(client, "mem_claim", space=case, slot=SLOT, value="next", read_cut_seq=head)
                    self.assertEqual(saved["claim"]["causes"], [current["id"]])
                    self.claim("stale", *args, "--read-cut-seq", str(head), error="stale resurrection blocked")

    def test_late_cross_slot_parents_reconcile_warm_and_cold_views(self):
        peer = self.store.parent / "source"
        earlier, delayed = [], []
        for case in ("shared", "bridge"):
            args = ("--space", case)
            if case == "shared":
                parent = self.cli("claim", *args, "--slot", "source", "--value", "guess",
                                  "--trust", "hypothesis", "--session", "p", store=peer)["claim"]
                for session in ("a", "b"):
                    earlier.append(self.claim("8080", *args, "--trust", "hypothesis", "--session", session,
                                              "--causes", parent["id"], store=peer)["claim"])
            else:
                first = self.claim("8080", *args, store=peer)["claim"]
                parent = self.cli("claim", *args, "--slot", "source", "--value", "bridge",
                                  "--causes", first["id"], store=peer)["claim"]
                earlier.extend([first, self.claim("9090", *args, "--causes", parent["id"], store=peer)["claim"]])
            delayed.append(parent)

        def transfer(claims):
            path = self.store.parent / "part.jsonl"
            path.write_text("".join(json.dumps(c) + "\n" for c in claims))
            self.cli("admin", "import", path)

        transfer(earlier)
        with self.mcp(read_only=True) as warm:
            for case, parent in zip(("shared", "bridge"), delayed):
                with self.subTest(case=case):
                    args = dict(space=case, query=QUERY, verbose=True)
                    initial = self.call(warm, "mem_project", **args)
                    self.assertEqual(len(initial["hits"]), int(case == "shared"))
                    transfer([parent])
                    live = self.call(warm, "mem_project", **args)
                    with self.mcp(read_only=True) as cold:
                        fresh = self.call(cold, "mem_project", **args)
                        self.assertEqual(sum(hit["claim"]["slot"] == SLOT for hit in fresh["hits"]), int(case == "bridge"))
                        for field in ("frontier_hash", "hits", "conflicts", "full_text"):
                            self.assertEqual(live[field], fresh[field], (case, field))
                        self.assertEqual(self.call(warm, "mem_inspect", space=case)["counts"],
                                         self.call(cold, "mem_inspect", space=case)["counts"])

    def test_stale_writers_restart_and_arbitration(self):
        first = self.claim("8080")["claim"]
        self.claim("5555", "--space", "other")
        with self.mcp() as client:
            read = self.project(client)
            self.assertEqual(read["head_seq"], self.cli("project", "--query", QUERY)["head_seq"])
            self.assertIn('"8080"', read["full_text"])
            update = self.claim("9090", "--causes", first["id"])
            self.assertEqual(update["superseded_ids"], [first["id"]])
            current = self.project(client)
            self.assertIn('"9090"', current["full_text"])
            self.assertNotIn('"8080"', current["full_text"])
            for arguments in ({"causes": [first["id"]]}, {"read_cut_seq": read["head_seq"]}):
                self.call(client, "mem_claim", slot=SLOT, value="7070",
                          error="stale resurrection blocked", **arguments)
            self.assertEqual(self.project(client)["head_seq"], current["head_seq"])
            # A fresh read of the same slot can replace it even after a write elsewhere.
            self.claim("6666", "--space", "another")
            newer = self.call(client, "mem_claim", slot=SLOT, value="9091", read_cut_seq=current["head_seq"])
            self.assertEqual(newer["superseded_ids"], [update["claim"]["id"]])
            self.claim("7070", "--read-cut-seq", str(current["head_seq"]), error="stale resurrection blocked")
            self.claim("7070", "--causes", update["claim"]["id"], error="stale resurrection blocked")
            fork = self.claim("7070", "--read-cut-seq", "0")
            self.assertEqual(fork["status"], "contested")
            for resp in (self.project(client), self.cli("project", "--query", QUERY)):
                self.assertIn("!CONFLICT", resp["full_text"])
                self.assertIn("ARBITRATION_REQUIRED", resp["full_text"])
                for value in ("8080", "9090", "9091", "7070"):
                    self.assertNotIn(f'"{value}"', resp["full_text"])
            self.cli("admin", "compact")
            self.assertIn("!CONFLICT", self.project(client)["full_text"])

        with self.mcp() as restarted:
            self.call(restarted, "mem_claim", frame_id="old-frame", slot=SLOT, value="7070", error="frame_id")
            status = self.call(restarted, "mem_inspect", list_contested=True)
            conflict, = status["contested"]
            self.assertEqual(conflict["conflict_id"], fork["conflict_id"])
            self.assertCountEqual(conflict["tip_ids"], [fork["claim"]["id"], newer["claim"]["id"]])
            # Replacing only one of two live tips leaves the other intact.
            partial = self.call(restarted, "mem_claim", slot=SLOT, value="7071", causes=[fork["claim"]["id"]])
            self.assertEqual(partial["status"], "contested")
            live, = self.cli("inspect", "--contested")["contested"]
            self.assertCountEqual(live["tip_ids"], [partial["claim"]["id"], newer["claim"]["id"]])
            merged = self.claim("9443", "--causes", ",".join(live["tip_ids"]))
            self.assertCountEqual(merged["superseded_ids"], live["tip_ids"])
            self.assertIn('"9443"', self.project(restarted)["full_text"])
            self.assertNotIn("!CONFLICT", self.project(restarted)["full_text"])
            self.assertIn('"5555"', self.call(restarted, "mem_project", space="other", query=QUERY)["full_text"])
        self.assertEqual(self.cli("inspect", "--space", "default")["counts"]["active"], 1)
        self.assertIn('"9443"', self.cli("project", "--query", QUERY)["full_text"])

    def test_future_cut_cannot_supersede_unobserved_claims(self):
        self.claim("8080")
        with self.mcp() as client:
            self.call(client, "mem_claim", slot=SLOT, value="9090", read_cut_seq=2, error="read_cut_seq")
            self.claim("9090", "--read-cut-seq", "2", error="read_cut_seq")
            self.assertEqual(self.project(client)["head_seq"], 1)

    def test_same_head_store_replacement_invalidates_cached_mcp_results(self):
        peer = self.store.parent / "replacement"
        self.claim("fresh", store=peer)
        with self.mcp() as client:
            self.call(client, "mem_claim", slot=SLOT, value="previous", idempotency_key="retry")
            self.assertIn("previous", self.project(client)["full_text"])
            self.store.rename(self.store.parent / "original")
            peer.rename(self.store)
            current = self.project(client)
            self.assertEqual(current["head_seq"], 1)
            self.assertIn("fresh", current["full_text"])
            self.assertNotIn("previous", current["full_text"])
            saved = self.call(client, "mem_claim", slot=SLOT, value="now", idempotency_key="retry", read_cut_seq=1)
            self.assertEqual(saved["claim"]["seq"], 2)

    def test_idempotency_keys_are_local_to_each_space(self):
        with self.mcp() as client:
            for i, space in enumerate(("red", "blue"), 1):
                args = dict(space=space, slot=SLOT, value=f"entry-{i}", idempotency_key="retry")
                result = self.call(client, "mem_claim", **args)
                self.assertEqual(result["claim"]["space"], space)
                self.assertEqual(result["claim"]["seq"], i)
                self.assertEqual(self.call(client, "mem_claim", **args), result)
            self.assertEqual(self.project(client)["head_seq"], 2)

    def test_projection_keys_preserve_space_and_scope_boundaries(self):
        with self.mcp() as client:
            for delimiter in ("|default|global|", "\0default\0"):
                space = f"red{delimiter}topic"
                self.call(client, "mem_claim", space=space, slot="topic.port", value="private")
                source = self.call(client, "mem_project", space=space, query="port")
                self.assertIn("private", source["full_text"])
                other = self.call(client, "mem_project", space="red", query=f"topic{delimiter}port")
                self.assertEqual(other["space"], "red")
                self.assertNotIn("private", other["full_text"])
                self.assertEqual(other["hits"], [])

            scopes = [{"workspace": "work/r:api"}, {"workspace": "work", "repo": "api"}]
            for i, scope in enumerate(scopes):
                self.call(client, "mem_claim", slot=SLOT, value=f"value-{i}", **scope)
            hashes = set()
            for i, scope in enumerate(scopes):
                # Reuse both the full frame and prefix caches.
                for query in (QUERY, "port"):
                    frame = self.call(client, "mem_project", query=query, **scope)
                    self.assertIn(f"value-{i}", frame["full_text"])
                    self.assertNotIn(f"value-{1-i}", frame["full_text"])
                    hashes.add(frame["frontier_hash"])
            self.assertEqual(len(hashes), 2)

    def test_ambiguous_names_acronyms_negation_and_preference_reversal(self):
        with self.mcp() as writer:
            for slot, value in [
                ("springfield.illinois", "central"), ("springfield.massachusetts", "eastern"),
                ("大同.山西", "北方"), ("大同.台北", "南方"),
                ("build.cdn", "cache"), ("sales.cdn", "contacts"),
            ]:
                self.call(writer, "mem_claim", slot=slot, value=value)
            self.call(writer, "mem_claim", slot="mail.marketing", kind="rule", forbid=True,
                      rule="不要发送营销邮件", redirect="只发交易回执")
            first = self.call(writer, "mem_claim", slot="profile.language", session="first", value="English")
            self.call(writer, "mem_claim", slot="profile.language", session="second", value="简体中文",
                      causes=[first["claim"]["id"]])
        with self.mcp(read_only=True) as reader:
            for query, expected in [("Springfield Illinois", "springfield.illinois"),
                                    ("山西大同", "大同.山西"), ("sales CDN", "sales.cdn"),
                                    ("营销邮件", "mail.marketing"), ("profile language", "profile.language")]:
                frame = self.call(reader, "mem_project", query=query, max_tokens=256)
                self.assertEqual(frame["hits"][0]["slot"], expected)
                if query == "营销邮件":
                    self.assertIn("!FORBID", frame["full_text"])
                    self.assertIn('=> USE "只发交易回执"', frame["full_text"])
                if query == "profile language":
                    self.assertIn("简体中文", frame["full_text"])
                    self.assertNotIn("English", frame["full_text"])

    def test_related_hits_match_a_fresh_reader_after_updates(self):
        names = "violet lavender magnolia verbena hibiscus narcissus chamomile camellia".split()

        def projections(client):
            return [self.call(client, "mem_project", query=q, max_tokens=512, limit=16) for q in names]

        with self.mcp() as writer:
            ids = []
            for i, name in enumerate(names):
                claim = self.call(writer, "mem_claim", slot=f"orchard.{name}", value=f"garden{i}")
                ids.append(claim["claim"]["id"])
                if i == 1:
                    frame = self.call(writer, "mem_project", query=names[0])
                    hits = frame["hits"]
                    self.assertIn("graph", hits[1]["channels"])
                    self.assertNotIn("garden1", frame["full_text"])
                    self.assertNotIn(ids[1], frame["emitted_claim_ids"])
            for step in ("append", "replace", "fork"):
                if step != "append":
                    causes = [ids[3]] if step == "replace" else []
                    self.call(writer, "mem_claim", slot="orchard.verbena", value=step, causes=causes)
                warm = projections(writer)
                with self.mcp(read_only=True) as reader:
                    cold = projections(reader)
                for name, first, second in zip(names, warm, cold, strict=True):
                    with self.subTest(step=step, name=name):
                        self.assertEqual(first["hits"], second["hits"])
                        self.assertEqual(first["full_text"], second["full_text"])

    def test_candidate_limits_use_the_same_order_after_restart(self):
        # Exercise the empty-query cap, the edit-distance vocabulary cap and
        # the fallback for a term shared by more than 512 live documents.
        cases = [
            ("empty", "", [(f"case{i:04d}", "plain") for i in range(80)]),
            ("typo", "bryntx", [(f"case{i:04d}", "brynt" + chr(97 + i)) for i in reversed(range(22))]),
            ("common", "zz", [(f"case{i:04d}", "zz") for i in reversed(range(527))]),
        ]
        for space, query, facts in cases:
            with self.subTest(space=space), self.mcp() as writer:
                args = dict(space=space, query=query, max_tokens=512, limit=16, snapshot=not query)
                for i, (slot, value) in enumerate(facts):
                    result = self.call(writer, "mem_claim", space=space, slot=slot, value=value)
                    if i == 0:
                        first = result["claim"]["id"]
                    if i == 1:
                        self.call(writer, "mem_project", **args)
                if space == "typo":
                    self.call(writer, "mem_claim", space=space, slot=facts[0][0], value="unrelated", causes=[first])
                warm = self.call(writer, "mem_project", **args)
                self.assertTrue(warm["hits"])
                with self.mcp(read_only=True) as reader:
                    cold = self.call(reader, "mem_project", **args)
                self.assertEqual(warm["hits"], cold["hits"])
                self.assertEqual(warm["full_text"], cold["full_text"])

    def test_graph_prefix_and_explanation_cutoffs_survive_restart(self):
        def project(client, space, query, **extra):
            return self.call(client, "mem_project", space=space, query=query, max_tokens=512, **extra)

        def compare(writer, space, query, **extra):
            warm = project(writer, space, query, **extra)
            with self.mcp(read_only=True) as reader:
                self.assertEqual(warm, project(reader, space, query, **extra))
            return warm

        with self.mcp() as writer:
            parent = self.call(writer, "mem_claim", space="graph", slot="birthplace", value="hydrology")
            project(writer, "graph", "birthplace")
            for i in reversed(range(290)):
                self.call(writer, "mem_claim", space="graph", slot=f"planet{i:04d}", value="none",
                          causes=[parent["claim"]["id"]])
            with self.subTest(space="graph"):
                frame = compare(writer, "graph", "birthplace", limit=16)
                self.assertIn("graph", frame["hits"][1]["channels"])

            for i in range(72):
                self.call(writer, "mem_claim", space="set", slot="roster", value=f"child{i}", cardinality="set")
                if i == 65:
                    project(writer, "set", "ros")
            for prefix in ("ros", "rost", "roste"):
                with self.subTest(space="set", prefix=prefix):
                    frame = compare(writer, "set", prefix, limit=100)
                    self.assertEqual(len(frame["hits"]), 64)

            for i in reversed(range(40)):
                self.call(writer, "mem_claim", space="ideas", slot=f"acorn{i:03d}.port", value="client",
                          trust="hypothesis")
                if i == 38:
                    project(writer, "ideas", "port")
            with self.subTest(space="ideas"):
                frame = compare(writer, "ideas", "port", explain=True, verbose=True)
                self.assertEqual(len(frame["explanation"]["excluded"]), 32)

    def test_conflicts_and_inspect_lists_are_stable_before_applying_limits(self):
        def read(client):
            frame = self.call(client, "mem_project", query="", snapshot=True, include_evidence=True)
            status = self.call(client, "mem_inspect", list_contested=True, list_tentative=True,
                               list_drifted=True, limit=2)
            return frame, status

        with self.mcp() as writer:
            names = ("violet", "orange", "green", "blue")
            # Expiration invalidates a cached space. Warm it after the
            # leases so that adding the conflicts really is incremental.
            for name in names:
                self.call(writer, "mem_claim", slot=f"lease.{name}", value=name, lease_seconds=0)
            read(writer)
            for name in names:
                for color in ("light", "dark"):
                    self.call(writer, "mem_claim", slot=f"theme.{name}", value=color)
                self.call(writer, "mem_claim", slot=f"idea.{name}", value=name, trust="hypothesis")
            frame, status = read(writer)
            with self.mcp(read_only=True) as reader:
                cold, reopened = read(reader)
        self.assertEqual(len(frame["conflicts"]), 4)
        for key, prefix in (("contested", "theme"), ("tentative", "idea"), ("drifted", "lease")):
            with self.subTest(key=key):
                self.assertEqual([x["slot"] for x in status[key]], [f"{prefix}.blue", f"{prefix}.green"])
                self.assertEqual(status[key], reopened[key])
        self.assertEqual(frame, cold)

    def test_provenance_stays_in_space(self):
        parent = self.claim("8080")["claim"]["id"]
        child = self.claim("8443", "--causes", parent, "--space", "other")["claim"]["id"]
        with self.mcp() as client:
            resp = self.call(client, "mem_deref", space="other", ids=[parent, child], include_provenance=True)
            self.assertEqual(resp["not_found"], [parent])
            self.assertEqual([c["id"] for c in resp["claims"]], [child])
            self.assertEqual(resp["provenance"], [])

    def test_deref_bounds_provenance_and_keeps_most_recent_ancestors(self):
        with self.mcp() as client:
            chain = []
            for i in range(48):
                result = self.call(client, "mem_claim", slot=SLOT, value=f"port-{i}", causes=chain[-1:])
                chain.append(result["claim"]["id"])
            result = self.call(client, "mem_deref", ids=chain[-1:], include_provenance=True)
            self.assertTrue(result["truncated"])
            self.assertEqual(result["claims"][0]["id"], chain[-1])
            ancestors = [c["id"] for c in result["provenance"]]
            self.assertTrue(ancestors)
            self.assertEqual(ancestors, chain[-2::-1][:len(ancestors)])
            size = sum(len(json.dumps(c, separators=(",", ":")).encode())
                       for c in result["claims"] + result["provenance"])
            self.assertEqual(result["total_bytes"], size)
            self.assertLessEqual(size, 16384)

    def test_small_blob_limit_does_not_discard_explicit_claims(self):
        with self.mcp() as client:
            claim = self.call(client, "mem_claim", kind="blob", slot="test.data", hint="check", blob_data="synthetic")["claim"]
            blob_id, = claim["blobs"]
            for ids in ([claim["id"], blob_id], [blob_id, claim["id"]]):
                result = self.call(client, "mem_deref", ids=ids, byte_limit=3)
                self.assertEqual(result["claims"][0]["id"], claim["id"])
                self.assertEqual(result["blobs"][0]["text_utf8"], "syn")
                self.assertTrue(result["truncated"])

    def test_rejected_claims_do_not_persist_blob_data(self):
        first = self.claim("8080")["claim"]["id"]
        self.claim("9090", "--causes", first)
        before = fingerprint(self.store)
        with self.mcp() as client:
            args = dict(slot=SLOT, kind="blob", blob_data="uncommitted payload")
            self.call(client, "mem_claim", **{**args, "slot": "bad|slot"}, error="slot")
            self.call(client, "mem_claim", **args, causes=[first], error="stale resurrection blocked")
            self.call(client, "mem_claim", **args, hint="test", read_cut_seq=3, error="read_cut_seq")
            self.call(client, "mem_claim", **args, hint="test", causes=[first], error="stale resurrection blocked")
            self.call(client, "mem_claim", slot=SLOT, value="long note " * 600, causes=[first],
                      error="stale resurrection blocked")
            self.assertEqual(self.call(client, "mem_inspect")["total_blobs"], 0)
        self.cli("claim", "--slot", SLOT, "--kind", "blob", "--hint", "test", "--blob-data", "uncommitted",
                 "--causes", first, error="stale resurrection blocked")
        self.assertEqual(fingerprint(self.store), before)

    def test_blob_previews_and_content_share_the_same_redaction(self):
        sample = "Ab12Cd34" + "Ef56Gh78"
        cli_args = ("claim", "--slot", "api_key", "--kind", "blob", "--blob-data", sample)
        rpc_args = dict(slot="api_key", kind="blob", blob_data=sample)
        self.cli(*cli_args, "--strict-secrets", "--hint", "build", error="GENERIC_SECRET_KV")
        with self.mcp(strict_secrets=True) as client:
            self.call(client, "mem_claim", **rpc_args, error="GENERIC_SECRET_KV")
            stats = self.call(client, "mem_inspect")
            self.assertEqual((stats["total_claims"], stats["total_blobs"]), (0, 0))

        first = self.cli(*cli_args)
        with self.mcp() as client:
            second = self.call(client, "mem_claim", **rpc_args, space="other", hint="build")
            third = self.call(client, "mem_claim", kind="blob", slot="note", blob_data="first line\nsecond")
            self.assertIn("note: first line", json.dumps(third))
            self.assertIn("[REDACTED:", json.dumps(first))
            for response in (first, second):
                self.assertNotIn(sample, json.dumps(response))
                blob_id, = response["claim"]["blobs"]
                result = self.call(client, "mem_deref", ids=[blob_id])
                self.assertEqual(result["blobs"][0]["text_utf8"], "[REDACTED:GENERIC_SECRET_KV]")
        export = self.store.parent / "scrubbed.jsonl"
        self.cli("admin", "export", "--out", export)
        self.assertNotIn(sample, export.read_text())
        blobs = [base64.b64decode(row["data_b64"], validate=True)
                 for row in map(json.loads, export.read_text().splitlines()) if row.get("_norma_blob")]
        self.assertIn(b"[REDACTED:GENERIC_SECRET_KV]", blobs)
        self.assertNotIn(sample.encode(), b"".join(blobs))

        ref = self.cli("claim", "--slot", "doc", "--kind", "blob",
                       "--hint", "build", "--blob-data", sample)["claim"]["blobs"][0]
        before = fingerprint(self.store)
        for strict in (False, True):
            with self.mcp(strict_secrets=strict) as client:
                self.call(client, "mem_claim", slot="api_key", kind="blob", value=ref,
                          hint="build", error="GENERIC_SECRET_KV")
        self.assertEqual(fingerprint(self.store), before)

    def test_utf8_blob_pages_are_bounded_and_lossless(self):
        data = '中文🙂"\n' * 2600
        with self.mcp() as client:
            claim = self.call(client, "mem_claim", slot="run.log", kind="blob", hint="test", blob_data=data)["claim"]
            blob_id, = claim["blobs"]
            short = self.call(client, "mem_deref", ids=[blob_id], byte_limit=8)["blobs"][0]
            self.assertEqual(short["text_utf8"], "中文")
            self.assertEqual(short["byte_len"], 6)
            offset, chunks = 0, []
            while offset < len(data.encode()):
                result = self.call(client, "mem_deref", ids=[blob_id], byte_offset=offset)
                self.assertLessEqual(len(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode()), 16384)
                page, = result["blobs"]
                self.assertEqual(page["byte_offset"], offset)
                chunks.append(page["text_utf8"])
                self.assertEqual(page["byte_len"], len(chunks[-1].encode()))
                self.assertGreater(page["byte_len"], 0)
                offset += page["byte_len"]
                self.assertEqual(page["truncated"], offset < len(data.encode()))
            self.assertEqual("".join(chunks), data)

    def test_mixed_binary_deref_charges_both_claim_and_slice(self):
        path = self.store.parent / "sample.bin"
        path.write_bytes(b"\xff" * 20_000)
        claim = self.cli("claim", "--kind", "blob", "--slot", "run.binary", "--hint", "test",
                         "--blob-file", path)["claim"]
        with self.mcp(read_only=True) as client:
            result = self.call(client, "mem_deref", ids=[claim["id"], *claim["blobs"]])
            self.assertLessEqual(result["total_bytes"], 16384)
            self.assertTrue(result["truncated"])
            self.assertEqual(len(result["claims"]), 1)
            page, = result["blobs"]
            self.assertFalse(page.get("text_utf8"))
            self.assertGreater(page["byte_len"], 0)
            self.assertLess(page["byte_len"], 16384)

    def test_oversized_mcp_hit_lists_keep_top_results_and_report_clipping(self):
        with self.mcp() as client:
            for i in range(256):
                self.call(client, "mem_claim", slot=f"session.document{i}.longitudinal_observation",
                          value=f"hydrology sample {i}")
            args = dict(query="hydrology", max_tokens=256)
            expected = self.call(client, "mem_project", limit=8, **args)
            clipped = self.call(client, "mem_project", limit=256, **args)
            self.assertEqual(len(expected["hits"]), 8)
            self.assertEqual(clipped["hits"][:8], expected["hits"])
            self.assertLess(len(clipped["hits"]), 256)
            self.assertTrue(clipped["truncated"])
            self.assertEqual(clipped["full_text"], expected["full_text"])
            self.assertLessEqual(len(json.dumps(clipped, ensure_ascii=False, separators=(",", ":")).encode()), 32768)

    def test_two_writers_can_append_without_reading_after_open_or_compaction(self):
        with self.mcp() as first, self.mcp() as second:
            initial = self.call(first, "mem_claim", slot=SLOT, value="8080")
            observed = self.call(second, "mem_claim", slot="peer.host", value="edge")
            self.assertEqual(observed["claim"]["seq"], 2)
            self.cli("admin", "compact")
            updated = self.call(first, "mem_claim", slot=SLOT, value="9090", causes=[initial["claim"]["id"]])
            self.assertEqual(updated["claim"]["seq"], 3)
            self.assertIn('"9090"', self.project(second)["full_text"])

            def append(client, prefix):
                return [self.call(client, "mem_claim", slot=f"{prefix}.key{i}", value=str(i))["claim"]["seq"]
                        for i in range(12)]

            with ThreadPoolExecutor(max_workers=2) as pool:
                a = pool.submit(append, first, "first")
                b = pool.submit(append, second, "second")
                self.assertCountEqual(a.result() + b.result(), range(4, 28))
            for client in (first, second):
                self.assertEqual(self.call(client, "mem_inspect")["counts"]["active"], 26)
        self.assertEqual(self.cli("inspect", "--doctor")["head_seq"], 27)

    def test_writer_can_reference_a_new_peer_blob_without_a_prior_read(self):
        with self.mcp() as writer, self.mcp() as peer:
            for i, body in enumerate(("staging ready", "已部署")):
                added = self.call(writer, "mem_claim", slot=f"build.log{i}", kind="blob",
                                  blob_data=body, hint="report")["claim"]
                blob_id, = added["blobs"]
                if i:
                    self.cli("admin", "compact")
                # A write must work even if the peer has never read the new head.
                linked = self.call(peer, "mem_claim", slot=f"release.report{i}", kind="blob",
                                   value=blob_id)["claim"]
                self.assertEqual(linked["blobs"], [blob_id])
                self.assertEqual(linked["seq"], added["seq"] + 1)
                loaded = self.call(peer, "mem_deref", ids=[blob_id])
                self.assertEqual(loaded["blobs"][0]["text_utf8"], body)
        status = self.cli("inspect", "--doctor")
        self.assertEqual((status["total_claims"], status["total_blobs"]), (4, 2))

    def test_duplicate_blob_does_not_hold_the_writer_lock(self):
        with self.mcp() as writer:
            for i in range(2):
                self.call(writer, "mem_claim", slot=f"build.log{i}", kind="blob", hint="build", blob_data="same")
            status = self.cli("inspect")
            self.assertEqual(status["total_blobs"], 1)
            self.assertEqual(status["total_claims"], 2)

    def test_directory_sync_is_idempotent_and_concurrent_in_both_directions(self):
        peer = self.store.parent / "peer"
        peer.mkdir(mode=0o700)
        self.claim("8080")
        self.assertEqual(self.cli("admin", "sync", self.store)["merged_added"], 0)
        self.claim("7070", store=peer)
        with ThreadPoolExecutor(max_workers=2) as pool:
            a = pool.submit(self.cli, "admin", "sync", peer)
            b = pool.submit(self.cli, "admin", "sync", self.store, store=peer)
            self.assertEqual(a.result()["merged_added"], 1)
            self.assertEqual(b.result()["merged_added"], 1)
        self.assertEqual(self.cli("admin", "sync", peer)["merged_added"], 0)
        left, = self.cli("inspect", "--contested")["contested"]
        right, = self.cli("inspect", "--contested", store=peer)["contested"]
        self.assertEqual(left["conflict_id"], right["conflict_id"])

    def test_jsonl_round_trip_scopes_claims_and_their_referenced_blobs(self):
        peer = self.store.parent / "receiver"
        peer.mkdir(mode=0o700)
        exported = self.store.parent / "all.jsonl"
        blobs = {}
        for space in ("blue", "red"):
            result = self.cli("claim", "--kind", "blob", "--space", space, "--slot", "build.log",
                              "--hint", "build", "--blob-data", f"payload {space}")
            blobs[space], = result["claim"]["blobs"]
        self.claim("_norma_blob", "--space", "blue")
        report = self.cli("admin", "export", "--out", exported)
        self.assertEqual((report["claims_exported"], report["blobs_exported"]), (3, 2))
        stream = subprocess.check_output(
            [BIN, "--data-dir", self.store, "admin", "export", "--out", "-"],
            env=self.env, stdin=subprocess.DEVNULL, timeout=10,
        )
        self.assertEqual(stream, exported.read_bytes())
        self.assertEqual(exported.stat().st_mode & 0o777, 0o600)
        subset = self.store.parent / "blue.jsonl"
        self.cli("admin", "export", "--space", "blue", "--out", subset)
        self.assertEqual(len(subset.read_text().splitlines()), 3)
        self.assertNotIn(blobs["red"], subset.read_text())

        before = fingerprint(peer)
        for mode in ("--verify-only", "--dry-run"):
            preview = self.cli("admin", "import", exported, "--space", "blue", mode, store=peer)
            self.assertEqual(preview["claims_imported"], 2)
            self.assertEqual(fingerprint(peer), before)
        for expected in ((2, 1), (0, 0)):
            synced = self.cli("admin", "sync", exported, "--space", "blue", store=peer)
            self.assertEqual((synced["merged_added"], synced["blobs_synced"]), expected)
        status = self.cli("inspect", store=peer)
        self.assertEqual((status["total_claims"], status["total_blobs"]), (2, 1))
        found = self.cli("deref", blobs["red"], blobs["blue"], store=peer)
        self.assertEqual(found["not_found"], [blobs["red"]])
        self.assertEqual(found["blobs"][0]["text_utf8"], "payload blue")
        self.assertIn('"_norma_blob"', self.cli("project", "--space", "blue", "--query", QUERY, store=peer)["full_text"])
        self.assertEqual(self.cli("admin", "import", exported, "--space", "red", store=peer)["claims_imported"], 1)
        self.assertEqual(self.cli("inspect", store=peer)["total_blobs"], 2)

    def test_incomplete_transfers_fail_before_appending_any_claim_or_blob(self):
        peer = self.store.parent / "receiver"
        self.claim("8080", store=peer)
        for value in ("one", "two"):
            self.cli("claim", "--kind", "blob", "--slot", f"demo.{value}",
                     "--hint", "demo", "--blob-data", value)
        exported = self.store.parent / "all.jsonl"
        self.cli("admin", "export", "--out", exported)
        lines = exported.read_bytes().splitlines(keepends=True)
        self.assertEqual(len(lines), 4)
        # A transfer can end on a valid record boundary, leaving valid JSON.
        exported.write_bytes(b"".join(lines[:-1]))
        before = fingerprint(peer)
        for command in (("import", exported, "--verify-only"), ("import", exported, "--dry-run"),
                        ("import", exported), ("sync", exported)):
            self.cli("admin", *command, store=peer, error="missing referenced blob")
            self.assertEqual(fingerprint(peer), before)
        (self.store / "norma.blobs").unlink()
        self.cli("admin", "sync", self.store, store=peer, error="missing referenced blob")
        self.assertEqual(fingerprint(peer), before)

    def test_backup_rejects_unreadable_historical_attachments_before_writing(self):
        item = self.cli("claim", "--kind", "blob", "--slot", SLOT, "--hint", "log",
                        "--blob-data", "first payload")
        ref, = item["claim"]["blobs"]
        self.claim("superseded")
        self.cli("admin", "compact")
        path = self.store / "norma.blobs"
        original = path.read_bytes()
        peer = self.store.parent / "other"
        self.cli("claim", "--kind", "blob", "--slot", SLOT, "--hint", "log",
                 "--blob-data", "other payload", store=peer)
        # The raw length is a frame header field, outside the body checksum.
        wrong_length = original[:12] + (42).to_bytes(4, "little") + original[16:]
        for name, data in (("missing", None), ("torn", original[:-3]),
                           ("unrelated", (peer / "norma.blobs").read_bytes()),
                           ("wrong-length", wrong_length)):
            with self.subTest(name=name):
                if data is None:
                    path.unlink()
                else:
                    path.write_bytes(data)
                    path.chmod(0o600)
                before = fingerprint(self.store)
                out = self.store.parent / name
                self.cli("admin", "export", "--format", "backup", "--out", out, error="rebuild required")
                self.assertFalse(out.exists())
                diagnosis = subprocess.run(
                    [BIN, "--data-dir", self.store, "inspect", "--doctor", "--json"],
                    env=self.env, input="", capture_output=True, text=True, timeout=10,
                )
                self.assertEqual(diagnosis.returncode, 1)
                report = json.loads(diagnosis.stdout)
                self.assertFalse(report["healthy"])
                self.assertNotIn("blobs:ok", report["checks"])
                with self.mcp(read_only=True) as reader:
                    self.assertFalse(self.call(reader, "mem_inspect", include_doctor=True)["doctor"]["healthy"])
                self.assertEqual(fingerprint(self.store), before)
        path.write_bytes(original)
        out = self.store.parent / "backup"
        self.assertEqual(self.cli("admin", "export", "--format", "backup", "--out", out)["blobs_exported"], 1)
        self.assertTrue(self.cli("inspect", "--doctor", store=out)["healthy"])
        self.assertEqual(self.cli("deref", ref, store=out)["blobs"][0]["text_utf8"], "first payload")

    def test_only_one_exporter_can_publish_a_backup_at_a_given_destination(self):
        # Separate source stores make a snapshot and blob file from different
        # exporters easy to detect even when both files are valid individually.
        sources = []
        for i in range(4):
            store = self.store.parent / f"source-{i}"
            fixture = self.store.parent / f"fixture-{i}"
            fixture.write_bytes(random.Random(i).randbytes(256 * 1024))
            claim = self.cli("claim", "--kind", "blob", "--slot", SLOT, "--hint", "fixture",
                             "--blob-file", fixture, store=store)["claim"]
            sources.append((store, claim["blobs"][0]))
        with ThreadPoolExecutor(max_workers=len(sources)) as pool:
            for i in range(4):
                out = self.store.parent / f"backup-{i}"
                if i % 2:
                    out.mkdir(mode=0o700)
                start = Barrier(len(sources), timeout=10)

                def export(source):
                    start.wait()
                    return subprocess.run(
                        [BIN, "--data-dir", source[0], "admin", "export", "--format", "backup", "--out", out, "--json"],
                        env=self.env, input="", capture_output=True, text=True, timeout=10,
                    )

                results = list(pool.map(export, sources))
                winners = [idx for idx, result in enumerate(results) if result.returncode == 0]
                self.assertEqual(len(winners), 1)
                for result in results:
                    if result.returncode:
                        self.assertIn("contains a store", result.stderr)
                self.assertTrue(self.cli("inspect", "--doctor", store=out)["healthy"])
                ref = sources[winners[0]][1]
                self.assertEqual(len(self.cli("deref", ref, store=out)["blobs"]), 1)

    def test_invalid_transfer_or_backup_preserves_existing_data(self):
        self.cli("claim", "--kind", "blob", "--slot", "demo.log", "--hint", "demo", "--blob-data", "sample")
        exported = self.store.parent / "good.jsonl"
        self.cli("admin", "export", "--out", exported)
        backup = self.store.parent / "backup"
        self.cli("admin", "export", "--format", "backup", "--out", backup)
        lock = backup / "norma.lock"
        self.assertEqual(lock.stat().st_mode & 0o777, 0o600)
        for lockless in (False, True):
            if lockless:
                lock.unlink()  # A backup produced before destination reservation.
            before = fingerprint(backup)
            self.cli("admin", "export", "--format", "backup", "--out", backup, error="contains a store")
            self.assertEqual(fingerprint(backup), before)
        self.assertEqual(self.cli("inspect", store=backup)["total_blobs"], 1)
        new_path = self.store.parent / "subset"
        self.cli("admin", "export", "--format", "backup", "--space", "default", "--out", new_path,
                 error="covers all spaces")
        self.assertFalse(new_path.exists())
        before = fingerprint(self.store)
        self.cli("admin", "export", "--out", self.store / "norma.log", error="reserved store filename")
        lines = exported.read_text().splitlines()
        self.assertEqual(len(lines), 2)
        for reason in ("marker", "length"):
            blob = json.loads(lines[-1])
            if reason == "marker":
                blob["_norma_blob"] = False
            else:
                blob["meta"]["byte_len"] += 1
            exported.write_text(lines[0] + "\n" + json.dumps(blob) + "\n")
            self.cli("admin", "sync", exported, error=f"invalid blob {reason}")
        self.assertEqual(fingerprint(self.store), before)

    def test_read_only_clients_preserve_files_and_recover_torn_tail(self):
        first = self.claim("8080")["claim"]["id"]
        log = self.store / "norma.log"
        with log.open("ab") as stream:
            stream.write(b"NLOG\x02")
        for f in self.store.iterdir():
            f.chmod(0o400)
        self.store.chmod(0o500)
        try:
            before = fingerprint(self.store)
            self.assertTrue(self.cli("inspect", "--doctor")["had_torn_tail"])
            self.assertIn('"8080"', self.cli("project", "--query", QUERY)["full_text"])
            with self.mcp(read_only=True) as reader:
                self.assertTrue(self.call(reader, "mem_inspect", include_doctor=True)["doctor"]["had_torn_tail"])
                self.assertIn('"8080"', self.project(reader)["full_text"])
                self.call(reader, "mem_claim", slot=SLOT, value="9090", error="read-only")
            self.assertEqual(before, fingerprint(self.store))
        finally:
            self.store.chmod(0o700)
            for f in self.store.iterdir():
                f.chmod(0o600)
        with self.mcp() as writer:
            self.call(writer, "mem_claim", slot=SLOT, value="9090", causes=[first])
        self.assertFalse(self.cli("inspect", "--doctor")["had_torn_tail"])
        self.assertIn('"9090"', self.cli("project", "--query", QUERY)["full_text"])

    def test_legacy_stores_are_rejected_before_any_write(self):
        digests = {name: sha for sha, name in (
            line.split() for line in (LEGACY / "SHA256SUMS").read_text().splitlines()
        )}
        for version in ("v0.4.2", "v0.4.4"):
            for name in ("nmg1.seg", "nmg1.meta"):
                data = (LEGACY / version / name).read_bytes()
                self.assertEqual(hashlib.sha256(data).hexdigest(), digests[f"{version}/{name}"])
                (self.store / name).write_bytes(data)
            for args in (("inspect",), ("claim", "--slot", SLOT, "--value", "7070"), ("mcp",), ("mcp", "--read-only")):
                with self.subTest(version=version, command=args):
                    before = fingerprint(self.store)
                    self.cli(*args, error="rebuild required")
                    self.assertEqual(before, fingerprint(self.store))

    def test_corrupt_snapshot_is_not_replaced(self):
        self.claim("8080")
        self.cli("admin", "compact")
        snap = self.store / "norma.snap"
        valid = snap.read_bytes()
        for invalid in (b"", valid[:-1], valid[:-1] + bytes([valid[-1] ^ 1])):
            with self.subTest(length=len(invalid)):
                snap.write_bytes(invalid)
                before = fingerprint(self.store)
                self.cli("inspect", error="rebuild required")
                self.claim("9090", error="rebuild required")
                self.assertEqual(before, fingerprint(self.store))

    def test_session_idempotency_survives_compaction_but_invalidates_on_store_change(self):
        for peer in (False, True):
            for read_first in (False, True):
                with self.subTest(peer=peer, read_first=read_first):
                    store = self.store.parent / f"idem-{peer}-{read_first}"
                    store.mkdir(mode=0o700)
                    with McpStdioClient(BIN, str(store), self.env, 10) as client:
                        args = dict(space="synthetic", slot="service.port", value="8080",
                                    idempotency_key="retry-after-compaction")
                        first = self.call(client, "mem_claim", **args)
                        expected_head = 1
                        if peer:
                            self.cli("claim", "--space", "synthetic", "--slot", "other.host",
                                     "--value", "edge", store=store)
                            expected_head = 2
                        self.cli("admin", "compact", store=store)
                        if read_first:
                            proj = self.call(client, "mem_project", space="synthetic",
                                             query="service port", max_tokens=256)
                            self.assertEqual(proj["head_seq"], expected_head)
                        retry = self.call(client, "mem_claim", **args)
                        self.assertEqual(retry["claim"]["id"], first["claim"]["id"])
                        self.assertEqual(retry, first)
                        self.assertEqual(
                            self.cli("inspect", store=store)["head_seq"], expected_head
                        )

        # Rollback to earlier backup and divergent higher-head store replacement
        # must invalidate both wire_cache and idemp_cache (with or without a read).
        for mode in ("rollback", "divergent"):
            for read_first in (False, True):
                with self.subTest(mode=mode, read_first=read_first):
                    store = self.store.parent / f"div-{mode}-{read_first}"
                    store.mkdir(mode=0o700)
                    backup = self.store.parent / f"bak-{mode}-{read_first}"
                    self.cli("claim", "--slot", SLOT, "--value", "base", store=store)
                    self.cli("admin", "export", "--format", "backup", "--out", backup, store=store)
                    replacement = self.store.parent / f"rep-{mode}-{read_first}"
                    if mode == "divergent":
                        replacement.mkdir(mode=0o700)
                        for i in range(4):
                            self.cli("claim", "--slot", f"alt.k{i}", "--value", f"div-{i}",
                                     store=replacement)
                    with McpStdioClient(BIN, str(store), self.env, 10) as client:
                        args = dict(slot=SLOT, value="v2", idempotency_key="retry-key",
                                    read_cut_seq=1)
                        first = self.call(client, "mem_claim", **args)
                        self.assertEqual(first["claim"]["seq"], 2)
                        self.assertIn("v2", self.project(client)["full_text"])
                        store.rename(self.store.parent / f"old-{mode}-{read_first}")
                        (backup if mode == "rollback" else replacement).rename(store)
                        expected_head = 1 if mode == "rollback" else 4
                        if read_first:
                            cur = self.project(client)
                            self.assertEqual(cur["head_seq"], expected_head)
                            self.assertNotIn("v2", cur["full_text"])
                        second = self.call(
                            client, "mem_claim", slot=SLOT, value="v-new",
                            idempotency_key="retry-key",
                            **({"read_cut_seq": 1} if mode == "rollback" else {}),
                        )
                        self.assertEqual(second["claim"]["seq"], expected_head + 1)
                        self.assertNotEqual(second["claim"]["id"], first["claim"]["id"])

    def test_concurrent_compaction_and_deref_never_report_corruption(self):
        kept = self.cli("claim", "--kind", "blob", "--slot", "report.kept",
                        "--hint", "kept", "--blob-data", "stable-body")["claim"]
        blob_id, = kept["blobs"]
        for i in range(10):
            self.cli("claim", "--kind", "blob", "--slot", f"temp.{i}",
                     "--hint", f"t{i}", "--blob-data", f"ephemeral-{i}")

        def compact_loop():
            for i in range(12):
                self.cli("claim", "--kind", "blob", "--slot", "report.churn",
                         "--hint", "churn", "--blob-data", f"orphan-{i}-" + ("x" * 128))
                self.cli("admin", "compact")

        def deref_loop():
            with McpStdioClient(BIN, str(self.store), self.env, 10, read_only=True) as reader:
                for _ in range(24):
                    res = self.call(reader, "mem_deref", ids=[blob_id])
                    self.assertEqual(res["blobs"][0]["text_utf8"], "stable-body")

        with ThreadPoolExecutor(max_workers=3) as pool:
            f_comp = pool.submit(compact_loop)
            f_r1 = pool.submit(deref_loop)
            f_r2 = pool.submit(deref_loop)
            f_comp.result()
            f_r1.result()
            f_r2.result()

    def test_since_seq_rejects_future_and_reports_lease_and_anchor_drift(self):
        ws = self.store.parent / "drift-ws"
        ws.mkdir(mode=0o700)
        cfg = ws / "app.cfg"
        cfg.write_text("mode=v1\n")
        self.cli("claim", "--slot", "cfg.file", "--value", "ok",
                 "--workspace-dir", ws, "--anchor-file", "app.cfg")
        self.cli("claim", "--slot", "tok.lease", "--value", "temp", "--lease-seconds", "0")
        head = self.cli("inspect")["head_seq"]

        # Future since_seq fails closed on both CLI and MCP.
        self.cli("project", "--since-seq", str(head + 1), error="since_seq")
        with self.mcp() as client:
            self.call(client, "mem_project", since_seq=head + 1, error="since_seq")
            # Mismatched known_prefix_hash with since_seq must emit ACTIVE_TRUTHS.
            mismatch = self.call(client, "mem_project", since_seq=head, workspace_dir=str(ws),
                                 known_prefix_hash="b3:0000000000000000")
            self.assertFalse(mismatch["prefix_unchanged"])
            self.assertIn("[ACTIVE_TRUTHS]", mismatch["full_text"])
            self.assertIn('cfg.file = "ok"', mismatch["full_text"])
            # Expired lease surfaces ^ DRIFTED even when since_seq == head.
            lease_delta = self.call(client, "mem_project", since_seq=head, verbose=True)
            self.assertIn("^ DRIFTED", lease_delta["delta_since_block"])
            self.assertIn("tok.lease", lease_delta["delta_since_block"])
            self.assertNotIn("unchanged=true", lease_delta["delta_since_block"])
            # File anchor drift surfaces ^ DRIFTED at since_seq == head.
            cfg.write_text("mode=v2\n")
            file_delta = self.call(client, "mem_project", since_seq=head,
                                   check_anchors=True, workspace_dir=str(ws), verbose=True)
            self.assertIn("^ DRIFTED", file_delta["delta_since_block"])
            self.assertIn("cfg.file", file_delta["delta_since_block"])
            self.assertNotIn("unchanged=true", file_delta["delta_since_block"])

    def test_structured_mcp_caps_and_non_frontier_tentative_listing(self):
        # P2-7a: Verified + Hypothesis on the same slot both match counts and list.
        self.cli("claim", "--slot", "svc.mode", "--value", "prod", "--trust", "verified")
        hyp = self.cli("claim", "--slot", "svc.mode", "--value", "canary",
                       "--trust", "hypothesis", "--session", "probe")["claim"]
        insp = self.cli("inspect", "--tentative")
        self.assertEqual(insp["counts"]["tentative"], 1)
        self.assertEqual([c["id"] for c in insp["tentative"]], [hyp["id"]])

        with self.mcp() as client:
            # P2-5: oversized mem_claim evidence stays valid ClaimResponse JSON <= 16 KiB.
            big_claim = self.call(client, "mem_claim", slot="big.ev", value="kept",
                                  evidence="E" * 18_000)
            self.assertTrue(big_claim["truncated"])
            self.assertNotIn("preview", big_claim)
            self.assertEqual(big_claim["claim"]["slot"], "big.ev")
            self.assertLessEqual(
                len(json.dumps(big_claim, ensure_ascii=False, separators=(",", ":")).encode()),
                16384,
            )
            # P2-5: oversized claim deref stays valid DerefResponse JSON <= 16 KiB.
            big_val = "word " * 3000
            cid = self.call(client, "mem_claim", slot="deref.big", value=big_val)["claim"]["id"]
            dr = self.call(client, "mem_deref", ids=[cid, big_claim["claim"]["id"]])
            self.assertLessEqual(
                len(json.dumps(dr, ensure_ascii=False, separators=(",", ":")).encode()),
                16384,
            )
            self.assertIn("claims", dr)
            self.assertNotIn("preview", dr)

            # P2-4 & P2-5: 50 tentative claims trigger structured mem_inspect cap and verbose fallback.
            for i in range(50):
                self.call(client, "mem_claim", space="cap_sp", slot=f"idea.{i:03d}",
                          value="x" * 350, trust="hypothesis", evidence="note " * 80)
            capped_insp = self.call(client, "mem_inspect", space="cap_sp",
                                    list_tentative=True, include_doctor=True, limit=50)
            self.assertTrue(capped_insp["truncated"])
            self.assertNotIn("preview", capped_insp)
            self.assertEqual(capped_insp["space_claims"], 50)
            self.assertEqual(capped_insp["counts"]["tentative"], 50)
            self.assertTrue(capped_insp["doctor"]["healthy"])
            self.assertLessEqual(
                len(json.dumps(capped_insp, ensure_ascii=False, separators=(",", ":")).encode()),
                16384,
            )
            verbose_proj = self.call(client, "mem_project", space="cap_sp",
                                     query="idea", include_tentative=True,
                                     verbose=True, limit=50, max_tokens=2048)
            self.assertTrue(verbose_proj.get("truncated"))
            self.assertLessEqual(
                len(json.dumps(verbose_proj, ensure_ascii=False, separators=(",", ":")).encode()),
                32768,
            )

    def test_retracted_plus_hypothesis_read_cut_and_bridge_stale_retract(self):
        # NEW-P2-1: Corroborated followup after retract + unconfirmed hypothesis
        # cites only the retract ID and stays active/visible in mem_project.
        base = self.claim("v1", "--space", "rhy")["claim"]
        retracted = self.cli("claim", "--space", "rhy", "--slot", SLOT,
                             "--kind", "retract", "--causes", base["id"])["claim"]
        hyp = self.claim("idea", "--space", "rhy", "--trust", "hypothesis", "--session", "probe")["claim"]
        with self.mcp() as client:
            head = self.call(client, "mem_project", space="rhy", query=QUERY)["head_seq"]
            saved = self.call(client, "mem_claim", space="rhy", slot=SLOT, value="v2",
                              trust="corroborated", read_cut_seq=head)
            self.assertEqual(saved["claim"]["causes"], [retracted["id"]])
            self.assertNotIn(hyp["id"], saved["claim"]["causes"])
            self.assertEqual(saved["status"], "active")
            proj = self.call(client, "mem_project", space="rhy", query=QUERY)
            self.assertIn('"v2"', proj["full_text"])
            self.assertNotIn("!CONFLICT", proj["full_text"])

        # Cross-slot bridge stale retraction fails closed with files unchanged.
        x1 = self.claim("first", "--space", "rbridge")["claim"]
        b1 = self.cli("claim", "--space", "rbridge", "--slot", "other.bridge",
                      "--value", "mid", "--causes", x1["id"])["claim"]
        self.cli("claim", "--space", "rbridge", "--slot", SLOT, "--kind", "retract",
                 "--causes", b1["id"])
        before = fingerprint(self.store)
        self.cli("claim", "--space", "rbridge", "--slot", SLOT, "--kind", "retract",
                 "--causes", x1["id"], error="stale resurrection blocked")
        self.assertEqual(fingerprint(self.store), before)

    def test_composite_kv_secrets_and_short_email_redaction(self):
        # NEW-P2-2 & NEW-P3-10: composite/leading-delimiter/inline-email secrets
        # in db_password and standalone 6-byte email.
        tok = "Ab12" + "Cd34" + "Ef56" + "Gh78"
        pw = "MyP4" + "ssWd" + "99!" + "Xy"
        samples = [
            ("[REDACTED:EMAIL]" + tok, tok),
            ("=" + tok, tok),
            ("alice@acme.org:" + pw, pw),
            ("reader@example.invalid:" + tok, tok),
        ]
        # Seed store once so MCP startup doesn't create norma.lock/norma.log on an empty dir.
        self.claim("seed", "--space", "seed_sp")
        for idx, (val, secret) in enumerate(samples):
            with self.subTest(case=idx):
                before = fingerprint(self.store)
                proc = subprocess.run(
                    [BIN, "--data-dir", self.store, "claim", "--slot", "db_password",
                     "--value", val, "--strict-secrets", "--json"],
                    env=self.env, input="", capture_output=True, text=True, timeout=10,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertNotIn(secret, proc.stderr)
                self.assertNotIn(secret, proc.stdout)
                self.assertEqual(fingerprint(self.store), before)
                with self.mcp(strict_secrets=True) as client:
                    ok, _, msg = client.call_tool(
                        "mem_claim", {"space": "default", "slot": "db_password", "value": val}
                    )
                    self.assertFalse(ok)
                    self.assertNotIn(secret, msg)
                self.assertEqual(fingerprint(self.store), before)

                redacted = self.cli("claim", "--space", f"rd{idx}", "--slot", "db_password",
                                    "--value", val)["claim"]["payload"]["fact"]["value"]
                self.assertNotIn(secret, redacted)
                self.assertIn("[REDACTED:", redacted)
                again = self.cli("claim", "--space", f"rdi{idx}", "--slot", "db_password",
                                 "--value", redacted)["claim"]["payload"]["fact"]["value"]
                self.assertEqual(again, redacted)

        # Pure placeholder passes --strict-secrets.
        pure = "[REDACTED:GENERIC_SECRET_KV]"
        ok_cli = self.cli("claim", "--space", "pure", "--slot", "db_password",
                          "--value", pure, "--strict-secrets")
        self.assertEqual(ok_cli["claim"]["payload"]["fact"]["value"], pure)
        with self.mcp(strict_secrets=True) as client:
            ok_mcp = self.call(client, "mem_claim", space="pure_m", slot="db_password", value=pure)
            self.assertEqual(ok_mcp["claim"]["payload"]["fact"]["value"], pure)

        # Standalone 6-byte email redacts in default mode and rejects in strict mode.
        short_email = "a@b.co"
        before = fingerprint(self.store)
        self.cli("claim", "--slot", "contact.email", "--value", short_email,
                 "--strict-secrets", error="EMAIL")
        with self.mcp(strict_secrets=True) as client:
            self.call(client, "mem_claim", slot="contact.email", value=short_email, error="EMAIL")
        self.assertEqual(fingerprint(self.store), before)
        c_red = self.cli("claim", "--space", "em_cli", "--slot", "contact.email",
                         "--value", short_email)["claim"]["payload"]["fact"]["value"]
        self.assertNotIn(short_email, c_red)
        self.assertIn("[REDACTED:EMAIL]", c_red)
        with self.mcp() as client:
            m_red = self.call(client, "mem_claim", space="em_mcp", slot="contact.email",
                              value=short_email)["claim"]["payload"]["fact"]["value"]
            self.assertNotIn(short_email, m_red)
            self.assertIn("[REDACTED:EMAIL]", m_red)

    def test_blob_source_kind_restrictions_and_empty_region_start(self):
        # NEW-P2-3 & NEW-P3-9
        blob_file = self.store.parent / "payload.txt"
        blob_file.write_text("attached body")
        ws = self.store.parent / "reg-ws"
        ws.mkdir(mode=0o700)
        before = fingerprint(self.store)

        with self.mcp() as client:
            for kind in (None, "fact", "rule", "procedure", "retract"):
                args = dict(slot="k.test", blob_data="nope")
                if kind is not None:
                    args["kind"] = kind
                ok, _, _ = client.call_tool("mem_claim", {"space": "default", **args})
                self.assertFalse(ok, f"expected MCP failure for kind={kind}")
            ok, _, _ = client.call_tool("mem_claim", {
                "space": "default", "slot": "k.reg", "value": "v",
                "workspace_dir": str(ws), "anchor_file": "a.md",
                "anchor_digest": "a" * 64, "region_start": "", "region_end": "END",
            })
            self.assertFalse(ok)
            self.assertEqual(self.call(client, "mem_inspect")["head_seq"], 0)

        for kind in (None, "fact", "rule", "procedure", "retract"):
            kind_flags = () if kind is None else ("--kind", kind)
            for src_flags in (("--blob-data", "nope"), ("--blob-file", blob_file)):
                self.cli("claim", "--slot", "k.test", *kind_flags, *src_flags, error="blob")
        self.cli("claim", "--kind", "blob", "--slot", "k.both", "--blob-data", "a",
                 "--value", "b", error="value")
        self.cli("claim", "--slot", "k.reg", "--value", "v", "--workspace-dir", ws,
                 "--anchor-file", "a.md", "--anchor-digest", "a" * 64,
                 "--region-start", "", "--region-end", "END", error="region-start")
        self.assertEqual(fingerprint(self.store), before)

        # Controls: rule and retract value fallback still succeed.
        rule = self.cli("claim", "--slot", "k.rule", "--kind", "rule", "--value", "do not push")["claim"]
        self.assertIn("rule", rule["payload"])
        retract = self.cli("claim", "--slot", "k.rule", "--kind", "retract",
                           "--value", "obsolete", "--causes", rule["id"])["claim"]
        self.assertIn("retract", retract["payload"])

        # CLI --kind blob --value "b3:00..." uploads literal UTF-8 as a new blob.
        lit = "b3:" + "0" * 64
        uploaded = self.cli("claim", "--kind", "blob", "--slot", "k.lit", "--value", lit)["claim"]
        bid, = uploaded["blobs"]
        self.assertEqual(self.cli("deref", bid)["blobs"][0]["text_utf8"], lit)

    def test_exact_4mib_claim_frame_boundary_and_atomic_batch(self):
        # NEW-P2-5: exact 4 MiB JSON frame at final assigned seq (head=1 and head=9),
        # with NO +20B padding assumption. Pad `evidence` so id/payload_hash stay valid.
        limit = 4 * 1024 * 1024
        seed_st = self.store.parent / "frame-seed"
        base_obj = self.cli("claim", "--slot", "big.frame", "--value", "ok", store=seed_st)["claim"]

        def build_padded(final_seq, total_bytes):
            obj = dict(base_obj)
            obj["seq"] = final_seq
            obj["evidence"] = ""
            base_len = len(json.dumps(obj, separators=(",", ":")).encode())
            obj["evidence"] = "e" * (total_bytes - base_len)
            encoded = json.dumps(obj, separators=(",", ":")).encode()
            self.assertEqual(len(encoded), total_bytes)
            return encoded

        for head_before, final_seq in ((0, 1), (9, 10)):
            for delta in (-1, 0, 1):
                with self.subTest(head_before=head_before, delta=delta):
                    st = self.store.parent / f"frame-{head_before}-{delta}"
                    st.mkdir(mode=0o700)
                    for i in range(head_before):
                        self.cli("claim", "--slot", f"seed.{i}", "--value", "ok", store=st)
                    encoded = build_padded(final_seq, limit + delta)
                    jl = self.store.parent / f"in-{head_before}-{delta}.jsonl"
                    jl.write_bytes(encoded + b"\n")
                    before = fingerprint(st)
                    if delta <= 0:
                        res = self.cli("admin", "import", jl, store=st)
                        self.assertEqual(res["claims_imported"], 1)
                        self.assertEqual(self.cli("inspect", store=st)["head_seq"], head_before + 1)
                    else:
                        self.cli("admin", "import", jl, store=st, error="4 MiB")
                        if head_before == 0:
                            self.assertFalse((st / "norma.blobs").exists())
                            log_path = st / "norma.log"
                            if log_path.exists():
                                self.assertEqual(log_path.read_bytes(), b"")
                            self.assertEqual(self.cli("inspect", store=st)["head_seq"], 0)
                        else:
                            self.assertEqual(fingerprint(st), before)

        # Multi-claim batch: claim 1 is a valid blob claim, claim 2 exceeds 4 MiB.
        peer = self.store.parent / "batch-peer"
        self.cli("claim", "--kind", "blob", "--slot", "b.ok", "--hint", "ok",
                 "--blob-data", "batch-blob-body", store=peer)
        batch_jl = self.store.parent / "batch.jsonl"
        self.cli("admin", "export", "--out", batch_jl, store=peer)
        lines = batch_jl.read_bytes().splitlines()
        oversized = build_padded(2, limit + 1)
        batch_jl.write_bytes(b"\n".join([*lines, oversized]) + b"\n")

        for cmd in ("import", "sync"):
            with self.subTest(batch_cmd=cmd):
                dst = self.store.parent / f"batch-dst-{cmd}"
                self.cli("claim", "--slot", "keep.one", "--value", "v", store=dst)
                before = fingerprint(dst)
                self.cli("admin", cmd, batch_jl, store=dst, error="4 MiB")
                self.assertEqual(fingerprint(dst), before)
                insp = self.cli("inspect", store=dst)
                self.assertEqual((insp["head_seq"], insp["total_blobs"]), (1, 0))

    def test_explicit_anchor_digest_enforces_workspace_confinement_trailing_slash(self):
        # NEW-P2-6
        ws = self.store.parent / "conf-ws"
        nested = ws / "nested"
        nested.mkdir(parents=True)
        src = nested / "source.md"
        src.write_text("inside\n")
        outside = self.store.parent / "other.md"
        outside.write_text("outside\n")
        link = ws / "link.md"
        link.symlink_to(outside)
        ws_slash = str(ws) + "/"
        digest = "a" * 64

        before = fingerprint(self.store)
        for bad, err in (
            ("../other.md", "not permitted"),
            (str(outside), "workspace"),
            ("link.md", "not permitted"),
        ):
            with self.subTest(bad=bad):
                self.cli("claim", "--slot", "anc.bad", "--value", "v",
                         "--workspace-dir", ws_slash, "--anchor-file", bad,
                         "--anchor-digest", digest, error=err)
        self.assertEqual(fingerprint(self.store), before)

        for idx, good in enumerate(("nested/source.md", str(src))):
            with self.subTest(good=good):
                saved = self.cli("claim", "--slot", f"anc.ok{idx}", "--value", "v",
                                 "--workspace-dir", ws_slash, "--anchor-file", good,
                                 "--anchor-digest", digest)
                self.assertEqual(saved["claim"]["seq"], idx + 1)

    def test_cross_space_late_grandparent_bridge_warm_vs_cold_parity(self):
        # NEW-P2-7: G(alpha) -> P(beta) -> C(alpha)
        peer = self.store.parent / "grand-peer"
        g = self.cli("claim", "--space", "alpha", "--slot", "zzz.grand",
                     "--value", "grand", store=peer)["claim"]
        p = self.cli("claim", "--space", "beta", "--slot", "mid.parent",
                     "--value", "parent", "--causes", g["id"], store=peer)["claim"]
        c = self.cli("claim", "--space", "alpha", "--slot", "aaa.child",
                     "--value", "child", "--causes", p["id"], store=peer)["claim"]

        def import_claims(claims):
            path = self.store.parent / "grand-part.jsonl"
            path.write_text("".join(json.dumps(x) + "\n" for x in claims))
            self.cli("admin", "import", path)

        import_claims([g, c])
        # Exercise Retract and expired Drifted writes in alpha before late bridge arrival.
        tmp = self.cli("claim", "--space", "alpha", "--slot", "tmp.ret", "--value", "gone")["claim"]
        self.cli("claim", "--space", "alpha", "--slot", "tmp.ret", "--kind", "retract",
                 "--causes", tmp["id"])
        self.cli("claim", "--space", "alpha", "--slot", "tmp.exp", "--value", "old",
                 "--lease-seconds", "0")

        with self.mcp(read_only=True) as warm:
            self.call(warm, "mem_project", space="alpha", query="zzz.grand", verbose=True)
            import_claims([p])
            live = self.call(warm, "mem_project", space="alpha", query="zzz.grand", verbose=True)
            with self.mcp(read_only=True) as cold:
                fresh = self.call(cold, "mem_project", space="alpha", query="zzz.grand", verbose=True)
        self.assertTrue(any(h["claim"]["slot"] == "zzz.grand" for h in live["hits"]))
        self.assertTrue(any(h["claim"]["slot"] == "zzz.grand" for h in fresh["hits"]))
        for field in ("frontier_hash", "hits", "conflicts", "full_text"):
            self.assertEqual(live[field], fresh[field], field)

    def test_invalid_blob_slot_and_admin_args_do_not_create_store(self):
        # NEW-P3-1
        cases = [
            (("claim", "--kind", "blob", "--slot", "bad|slot", "--blob-data", "x"), "slot"),
            (("admin", "export", "--format", "bogus"), "format"),
            (("admin", "import", str(self.store.parent / "nonexistent.jsonl")), "no such file"),
            (("admin", "sync", str(self.store.parent / "nonexistent")), "no such file"),
        ]
        for idx, (args, err) in enumerate(cases):
            with self.subTest(args=args):
                out = self.store.parent / f"no-store-{idx}"
                proc = subprocess.run(
                    [BIN, "--data-dir", out, *args, "--json"],
                    env=self.env, input="", capture_output=True, text=True, timeout=10,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertFalse(out.exists(), f"{args} created store dir unexpectedly")

    def test_multi_tip_drifted_set_slot_emits_each_drifted_line(self):
        # NEW-P3-7
        for mode in ("withdrawn", "mixed"):
            with self.subTest(mode=mode):
                space = f"drift_{mode}"
                self.cli("claim", "--space", space, "--slot", "set.tok", "--value", "t1",
                         "--cardinality", "set", "--lease-seconds", "0", "--session", "s1")
                self.cli("claim", "--space", space, "--slot", "set.tok", "--value", "t2",
                         "--cardinality", "set", "--lease-seconds", "0", "--session", "s2")
                head = self.cli("inspect", "--space", space)["head_seq"]
                if mode == "mixed":
                    self.cli("claim", "--space", space, "--slot", "set.tok", "--value", "live3",
                             "--cardinality", "set", "--session", "s3")
                with self.mcp(read_only=True) as client:
                    proj = self.call(client, "mem_project", space=space, query="set.tok",
                                     since_seq=head, verbose=True)
                delta = proj["delta_since_block"]
                drifted_lines = [ln for ln in delta.splitlines() if ln.startswith("^ DRIFTED")]
                self.assertEqual(len(drifted_lines), 2, delta)
                if mode == "mixed":
                    self.assertIn("live3", delta + proj["full_text"])

    def test_umask_077_rejects_0755_export_dest_and_keeps_0700_0600_modes(self):
        # NEW-P3-11
        st = self.store.parent / "perm-store"
        dest = self.store.parent / "perm-export"
        dest.mkdir(mode=0o755)
        os.chmod(dest, 0o755)

        def set_umask_077():
            os.umask(0o077)

        proc = subprocess.run(
            [BIN, "--data-dir", st, "claim", "--slot", SLOT, "--value", "ok", "--json"],
            env=self.env, input="", capture_output=True, text=True, timeout=10,
            preexec_fn=set_umask_077,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(st.stat().st_mode & 0o777, 0o700)
        for p in st.iterdir():
            if p.is_file():
                self.assertEqual(p.stat().st_mode & 0o777, 0o600, p.name)

        bad = subprocess.run(
            [BIN, "--data-dir", st, "admin", "export", "--format", "backup", "--out", dest, "--json"],
            env=self.env, input="", capture_output=True, text=True, timeout=10,
            preexec_fn=set_umask_077,
        )
        self.assertNotEqual(bad.returncode, 0)
        self.assertEqual(list(dest.iterdir()), [])

    def test_normal_auto_checkpoint_and_compact_orphan_cleanup(self):
        # Cross 2 MiB WAL using synthetic evidence to trigger normal auto-checkpoint.
        snap = self.store / "norma.snap"
        log = self.store / "norma.log"
        ev = "e" * 60_000
        triggered = False
        for i in range(45):
            self.cli("claim", "--slot", f"ckpt.s{i}", "--value", f"v{i}", "--evidence", ev)
            if snap.exists() and log.stat().st_size == 0:
                triggered = True
                break
        self.assertTrue(triggered, "expected auto-checkpoint to create norma.snap and truncate norma.log")

        # Add an orphan temp file; dry-run must leave it untouched, real compact cleans it up.
        orphan_tmp = self.store / ".norma.snap.blood-tmp-cli"
        orphan_tmp.write_bytes(b"orphan-tmp")
        before_snap = snap.read_bytes()
        head_before = self.cli("inspect")["head_seq"]
        self.cli("admin", "compact", "--dry-run")
        self.assertTrue(orphan_tmp.exists())
        self.assertEqual(snap.read_bytes(), before_snap)

        self.cli("admin", "compact")
        self.assertFalse(orphan_tmp.exists())
        self.assertTrue(snap.exists())
        self.assertEqual(log.stat().st_size, 0)
        self.assertEqual(self.cli("inspect")["head_seq"], head_before)

    def test_r68_ooo_log_tail_and_stale_prefix_corruption(self):
        # R68-P2-1: 512B OOO sector tail containing literal "NLOG" recovers cleanly.
        self.claim("v1", "--space", "ooo")
        lp = self.store / "norma.log"
        base = lp.read_bytes()
        self.assertLess(len(base), 512)
        padded = base + (b"\x00" * (512 - len(base))) + b"NLOG2 tail"
        lp.write_bytes(padded)
        doc = self.cli("inspect", "--doctor")
        self.assertTrue(doc["had_torn_tail"])
        self.assertEqual(doc["head_seq"], 1)
        self.claim("v2", "--space", "ooo")
        self.assertFalse(self.cli("inspect", "--doctor")["had_torn_tail"])

        # R68-P2-2: stale-prefix XLOG hiding valid seq > base_seq fails closed without truncating.
        st = self.store.parent / "r68-stale"
        self.cli("claim", "--slot", "st.1", "--value", "v1", store=st)
        self.cli("claim", "--slot", "st.2", "--value", "v2", store=st)
        self.cli("admin", "compact", store=st)
        self.cli("claim", "--slot", "st.3", "--value", "v3", store=st)
        st_lp = st / "norma.log"
        f3 = st_lp.read_bytes()
        # Craft a stale frame 2 (XLOG) before valid f3 (seq=3 > snap head=2).
        stale_xlog = b"XLOG" + f3[4:]
        st_lp.write_bytes(stale_xlog + f3)
        before = st_lp.read_bytes()
        self.cli("inspect", "--doctor", store=st, error="rebuild required")
        self.cli("claim", "--slot", "st.4", "--value", "v4", store=st, error="rebuild required")
        self.assertEqual(st_lp.read_bytes(), before)

    def test_r68_split_delim_chinese_kv_auth_header_and_benign_controls(self):
        # R68-P2-3 & R68-P3-2
        canary = "MyP4" + "ssW0" + "rd99" + "XyZ"
        cases = [
            ("api_key", f"a;{canary}"),
            ("密码", f"({canary})"),
            ("notes", f"密码=[REDACTED:0]{canary}"),
            ("notes", f"Authorization: Bearer [REDACTED:0]{canary}"),
        ]
        self.claim("seed", "--space", "seed")
        for i, (slot, val) in enumerate(cases):
            with self.subTest(slot=slot, val=val[:12]):
                before = fingerprint(self.store)
                proc = subprocess.run(
                    [BIN, "--data-dir", self.store, "claim", "--slot", slot,
                     "--value", val, "--strict-secrets", "--json"],
                    env=self.env, input="", capture_output=True, text=True, timeout=10,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertNotIn(canary, proc.stderr)
                self.assertEqual(fingerprint(self.store), before)
                masked = self.cli("claim", "--space", f"mk{i}", "--slot", slot,
                                  "--value", val)["claim"]["payload"]["fact"]["value"]
                self.assertNotIn(canary, masked)
                self.assertIn("[REDACTED:", masked)
        for slot, clean in (
            ("notes", "2026-12-30T10:00:00Z"),
            ("api_key", "example"),
            ("api_key", "[REDACTED:0]"),
        ):
            out = self.cli("claim", "--space", "benign", "--slot", slot,
                           "--value", clean, "--strict-secrets")["claim"]["payload"]["fact"]["value"]
            self.assertEqual(out, clean)

    def test_r68_dup_id_import_sync_and_anchor_mcp_cli_guards(self):
        # R68-P2-4: duplicate-ID JSONL import/sync deterministic CRDT winner + zero orphan blob on failure
        seed = self.store.parent / "r68-dup-seed"
        c_small = self.cli("claim", "--slot", "dup.k", "--value", "v", "--evidence", "alpha", store=seed)["claim"]
        c_big = dict(c_small, evidence="alphabet")
        self.assertEqual(c_small["id"], c_big["id"])
        jl_bf = self.store.parent / "bf.jsonl"
        jl_bl = self.store.parent / "bl.jsonl"
        jl_bf.write_text(json.dumps(c_big) + "\n" + json.dumps(c_small) + "\n")
        jl_bl.write_text(json.dumps(c_small) + "\n" + json.dumps(c_big) + "\n")
        for idx, jl in enumerate((jl_bf, jl_bl)):
            dst = self.store.parent / f"dup-dst-{idx}"
            r = self.cli("admin", "import", jl, store=dst)
            self.assertEqual((r["claims_imported"], r["skipped"]), (1, 1))
            got = self.cli("deref", c_small["id"], store=dst)["claims"][0]
            self.assertEqual(got["evidence"], "alpha")

        # R68-P3-3 & R68-P3-4: trailing-slash anchor dir, blank MCP anchors, ambiguous blob handle, blank bench --space
        ws = self.store.parent / "r68-ws"
        (ws / "sub").mkdir(parents=True)
        self.cli("claim", "--slot", "anc.dir", "--value", "v", "--workspace-dir", ws,
                 "--anchor-file", "sub/", "--anchor-digest", "a" * 64, error="directory")
        unused = self.store.parent / "r68-bench-unused"
        proc = subprocess.run(
            [BIN, "--data-dir", unused, "admin", "bench", "--space", "   ", "--json"],
            env=self.env, input="", capture_output=True, text=True, timeout=10,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertFalse(unused.exists())
        with self.mcp() as client:
            self.call(client, "mem_claim", slot="anc.b1", value="v", anchor_file="", error="anchor_file")
            self.call(client, "mem_claim", slot="anc.b2", value="v", anchor_digest="  ", error="anchor_digest")
            # Missing blob handle returns specific error message
            self.call(client, "mem_claim", slot="b.miss", kind="blob", value="b3:" + "f" * 64, error="blob not found")

    def test_two_tip_single_slot_drift(self):
        """A two-way conflict becomes active when one tip expires or its anchor changes."""
        slot = "svc.endpoint"
        values = ("first-value", "second-value")
        for kind in ("lease", "file", "region"):
            for expired in (0, 1):
                with self.subTest(kind=kind, expired=expired):
                    space = f"drift_{kind}_{expired}"
                    workspace = self.store.parent / space
                    workspace.mkdir(mode=0o700)
                    cfg = workspace / "app.cfg"
                    cfg.write_text("BEGIN\nold\nEND\n")
                    flags = ("--lease-seconds", "0")
                    anchor_opts = {}
                    if kind != "lease":
                        flags = ("--anchor-file", cfg.name, "--workspace-dir", workspace)
                        anchor_opts = dict(check_anchors=True, workspace_dir=str(workspace))
                        if kind == "region":
                            flags += ("--region-start", "BEGIN", "--region-end", "END")

                    claims = [
                        self.cli("claim", "--space", space, "--slot", slot, "--value", value,
                                 "--session", f"observer{i}", "--read-cut-seq", "0",
                                 *(flags if i == expired else ()))["claim"]
                        for i, value in enumerate(values)
                    ]
                    head = self.cli("inspect", "--space", space)["head_seq"]
                    params = dict(space=space, query=slot, since_seq=head, verbose=True, **anchor_opts)
                    lost_id = claims[expired]["id"][:11]
                    survivor_id = claims[1 - expired]["id"][:11]

                    def assert_delta(client):
                        delta = self.call(client, "mem_project", **params)["delta_since_block"]
                        drift = [line for line in delta.splitlines() if line.startswith("^ DRIFTED")]
                        self.assertEqual(drift, [f"^ DRIFTED [{lost_id}] {slot}"])
                        self.assertNotIn(values[expired], delta)
                        updates = [line for line in delta.splitlines() if line.startswith(f"~ [{survivor_id} ")]
                        self.assertEqual(len(updates), 1, delta)
                        self.assertIn(f'{slot} = "{values[1 - expired]}"', updates[0])
                        return delta

                    before = fingerprint(self.store)
                    with self.mcp(read_only=True) as client:
                        if kind != "lease":
                            if kind == "region":
                                cfg.write_text("BEGIN\nold\nEND\noutside the region\n")
                            unchanged = self.call(client, "mem_project", **params)["delta_since_block"]
                            self.assertIn("unchanged=true", unchanged)
                            self.assertNotIn("^ DRIFTED", unchanged)
                            cfg.write_text("BEGIN\nchanged\nEND\n")
                        hot = assert_delta(client)
                    with self.mcp(read_only=True) as reopened:
                        self.assertEqual(assert_delta(reopened), hot)
                    self.assertEqual(fingerprint(self.store), before)

                    # Retain the original cursor while only an unrelated slot advances the head.
                    self.cli("claim", "--space", space, "--slot", "other.key", "--value", "unrelated")
                    before = fingerprint(self.store)
                    with self.mcp(read_only=True) as client:
                        assert_delta(client)
                    self.assertEqual(fingerprint(self.store), before)

    def test_drift_alongside_an_independent_retraction(self):
        """Retracting B does not suppress the expiry of concurrent A; retracting A does."""
        slot = "cfg.endpoint"
        for retract_lease in (False, True):
            space = "retract_lease" if retract_lease else "retract_other"
            with self.subTest(space=space):
                def claim(*flags):
                    return self.cli("claim", "--space", space, "--slot", slot, *flags)["claim"]

                leased = claim("--value", "leased-value", "--session", "a", "--lease-seconds", "3600")
                other = claim("--value", "other-value", "--session", "b", "--read-cut-seq", "0")
                target = leased if retract_lease else other
                revocation = claim("--kind", "retract", "--causes", target["id"])
                self.assertEqual(revocation["causes"], [target["id"]])
                head = self.cli("inspect", "--space", space)["head_seq"]
                expiry = leased["anchors"][0]["lease_until_ms"]["unix_ms"]
                self.assertLess(revocation["created_ms"], expiry)
                before = fingerprint(self.store)
                with self.mcp(read_only=True) as client:
                    def delta(cursor, when):
                        data = self.call(client, "mem_project", space=space, query=slot,
                                         since_seq=cursor, as_of_ms=when, verbose=True)
                        projected = self.cli("project", "--space", space, "--query", slot,
                                             "--since-seq", str(cursor), "--as-of-ms", str(when))
                        self.assertEqual(data["delta_since_block"], projected["delta_since_block"])
                        return data["delta_since_block"]

                    self.assertIn("unchanged=true", delta(head, expiry - 1))
                    for cursor in (head, head - 1):
                        block = delta(cursor, expiry)
                        self.assertNotIn("leased-value", block)
                        if retract_lease:
                            self.assertNotIn("^ DRIFTED", block)
                            self.assertNotIn(leased["id"][:11], block)
                        else:
                            self.assertEqual(block.count("^ DRIFTED"), 1, block)
                            self.assertIn(f"^ DRIFTED [{leased['id'][:11]}] {slot}", block)
                            self.assertIn(f"- [{revocation['id'][:11]} ", block)
                            self.assertNotIn(other["id"][:11], block)
                            self.assertNotIn("other-value", block)
                self.assertEqual(fingerprint(self.store), before)

    def test_drift_omits_superseded_retracted_and_other_space_claims(self):
        # Controls: 1-tip full drift, 3->2 contested, superseded/retracted/other-space not leaked.
        sp = "r68ctrl"
        solo = self.cli("claim", "--space", sp, "--slot", "c.solo", "--value", "s",
                        "--lease-seconds", "0")["claim"]
        self.cli("claim", "--space", sp, "--slot", "c.c3", "--value", "a", "--session", "s1")
        self.cli("claim", "--space", sp, "--slot", "c.c3", "--value", "b", "--session", "s2")
        c3d = self.cli("claim", "--space", sp, "--slot", "c.c3", "--value", "c_exp",
                       "--session", "s3", "--lease-seconds", "0", "--read-cut-seq", "0")["claim"]
        old_l = self.cli("claim", "--space", sp, "--slot", "c.sup", "--value", "old",
                         "--lease-seconds", "0")["claim"]
        self.cli("claim", "--space", sp, "--slot", "c.sup", "--value", "new", "--causes", old_l["id"])
        ret_l = self.cli("claim", "--space", sp, "--slot", "c.ret", "--value", "ret",
                         "--lease-seconds", "0")["claim"]
        self.cli("claim", "--space", sp, "--slot", "c.ret", "--kind", "retract", "--causes", ret_l["id"])
        other_sp = self.cli("claim", "--space", "r68other", "--slot", "c.xs", "--value", "xs",
                            "--lease-seconds", "0")["claim"]
        head = self.cli("inspect", "--space", sp)["head_seq"]
        with self.mcp(read_only=True) as client:
            pc = self.call(client, "mem_project", space=sp, query="c", since_seq=head, verbose=True)
        dc = pc["delta_since_block"]
        self.assertIn(f"^ DRIFTED [{solo['id'][:11]}] c.solo", dc)
        self.assertIn(f"^ DRIFTED [{c3d['id'][:11]}] c.c3", dc)
        self.assertIn("! ", dc)
        for hidden in (old_l["id"][:11], ret_l["id"][:11], other_sp["id"][:11]):
            self.assertNotIn(hidden, dc)


if __name__ == "__main__":
    unittest.main()
