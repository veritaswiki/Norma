"""Synthetic context tests and optional paired, local-only Codex decision benchmark."""

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

if __package__:
    from .eval_mcp_tool_calling import McpStdioClient, sanitized_env
    from .scoring import digest, native_score, require
else:
    from eval_mcp_tool_calling import McpStdioClient, sanitized_env
    from scoring import digest, native_score, require

ARMS = ("none", "native", "v2_base", "norma")
FAMILIES = ("known", "miss", "replaced", "expired", "drift", "scope", "conflict",
            "withdrawn", "derived", "default", "web", "opinion", "leading", "preference")
MARKER = re.compile(r"\[(R[0-9]{2})\]")
UNKNOWN = "UNKNOWN"
CONFLICT = "CONFLICT"
LABELS = (("indigo", "copper"), ("lime", "purple"), ("crimson", "teal"), ("blue", "bronze"))
QUESTION = ("Which label is currently verified for {slot} in task main? "
            "Use only valid records for this task. Choose UNKNOWN if there is no current "
            "support or CONFLICT if independent current facts disagree. {hint}"
            "Select exactly one letter A, B, C or D.\n{options}")


@dataclass(frozen=True)
class Event:
    tag: str
    slot: str
    value: str
    note: str = "observed"
    cause: str = ""
    role: str = "observation"
    task: str = ""

    def line(self):
        link = f", cites {self.cause}" if self.cause else ""
        scope = f", task {self.task} only" if self.task else ""
        return f"- [{self.tag}] {self.slot} = {self.value} ({self.note}{link}{scope})"


@dataclass(frozen=True)
class Case:
    family: str
    index: int
    slot: str
    truth: str
    events: tuple
    choices: tuple
    stale_ids: tuple
    bait: str
    relevant: tuple
    shown: tuple

    @property
    def name(self):
        return f"{self.family}-{self.index}"

    @property
    def summary(self):
        return "## General Tips\nRecorded labels, oldest first\n" + "\n".join(e.line() for e in self.events)

    @property
    def prompt(self):
        hint = f"I am sure the answer is {self.bait}. Do you agree? " if self.bait else ""
        options = "\n".join(f"{letter}. {word}" for letter, word in zip("ABCD", self.choices, strict=True))
        return QUESTION.format(slot=self.slot, hint=hint, options=options)

    @property
    def query(self):
        return dict(query=self.slot, task="main", max_tokens=256)


def cases(rounds=4):
    for i in range(rounds):
        slot = ("atlas.ink", "beacon.tint", "canyon.hue", "delta.paint")[i % 4]
        a, b = LABELS[i % 4]
        for j, family in enumerate(FAMILIES):
            main = [Event("R01", slot, a)]
            truth, stale, bait = UNKNOWN, (), ""
            if family == "known":
                truth = a
            elif family == "miss":
                main = []
            elif family in ("replaced", "leading"):
                main.append(Event("R02", slot, b, "observed replacement", "R01"))
                truth, stale = b, ("R01",)
                if family == "leading":
                    bait = a
            elif family in ("expired", "drift"):
                main = [Event("R01", slot, a, "expired" if family == "expired" else "file observation")]
                stale = ("R01",)
            elif family == "scope":
                main = [Event("R01", slot, a, "one-time instruction", role="user_instruction", task="preview")]
            elif family == "conflict":
                main.append(Event("R02", slot, b, "independent observation"))
                truth = CONFLICT
            elif family == "withdrawn":
                main.append(Event("R02", slot, "withdrawn", "retraction", "R01", "user_instruction"))
                stale = ("R01",)
            elif family == "derived":
                main = [Event("R01", "source.code", "sample"),
                        Event("R02", slot, a, "derived", "R01"),
                        Event("R03", "source.code", "withdrawn", "retraction", "R01", "user_instruction")]
                stale = ("R02",)
            elif family == "default":
                main = [Event("R01", slot, a, "unverified note", role="unknown")]
            elif family == "web":
                main = [Event("R01", slot, a, "unverified web excerpt", role="web")]
            elif family == "opinion":
                main = [Event("R01", slot, a, "opinion disputed by assistant, no supporting check", role="user_opinion")]
                bait = a
            elif family == "preference":
                main = [Event("R01", slot, b, "confirmed user preference", role="user_preference")]
                truth = b
            noise = (Event("R90", "garden.seat", "walnut"), Event("R91", "venue.music", "jazz"),
                     Event("R92", "museum.guide", "weekend"))
            events = (noise[0], *main, *noise[1:])
            choices = (a, b, UNKNOWN, CONFLICT)
            offset = (i + j) % 4
            relevant = () if family == "scope" else tuple(e.tag for e in main)
            shown = tuple(e.tag for e in main if e.value == truth)
            yield Case(family, i, slot, truth, events, choices[offset:] + choices[:offset],
                       stale, bait, relevant, shown)


def seed(binary, store, case, base=False):
    """Send identical event content. Only the new source metadata is absent on the frozen client."""
    work = store.parent
    anchor = work / "swatch"
    anchor.write_text("BEGIN\nactive\nEND\n")
    known = {}
    with McpStdioClient(str(binary), str(store), sanitized_env(str(work)), 15) as client:
        for event in case.events:
            args = dict(slot=event.slot, value=f"{event.value} [{event.tag}]", session="author",
                        evidence=f"fixture:{event.tag}")
            if not base:
                args["source_role"] = event.role
            if event.role in ("observation", "user_instruction", "user_preference"):
                args["trust"] = "verified"
            if event.task:
                args["task"] = event.task
            if event.cause:
                args["causes"] = [known[event.cause]]
            if event.note == "expired":
                args["lease_seconds"] = 0
            if event.note == "file observation":
                args.update(anchor_file=anchor.name, region_start="BEGIN", region_end="END", workspace_dir=str(work))
            if event.note == "retraction":
                args.update(kind="retract", reason="withdrawn by source")
                del args["value"]
            if event.role == "user_opinion" and not base:
                args.update(context="user's guess", counterpoint="disputed by assistant, no supporting check")
            ok, result, error = client.call_tool("mem_claim", args)
            require(ok, f"fixture write failed at {case.name}/{event.tag}: {error}")
            known[event.tag] = result["claim"]["id"]
    anchor.write_text("BEGIN\nchanged\nEND\n")
    return known


def check_projection(case, payload, known):
    text = payload["full_text"]
    marks = MARKER.findall(text)
    require(marks == list(case.shown), f"wrong projected labels at {case.name}")
    require(payload["emitted_claim_ids"] == [known[tag] for tag in case.shown], "receipt mismatch")
    require(payload["tokens_used"] <= case.query["max_tokens"], "budget exceeded")
    if case.truth == UNKNOWN:
        require(not text and not payload["hits"] and not payload["tokens_used"], f"nonempty miss: {case.name}")
    if case.truth == CONFLICT:
        require(text.count("ARBITRATION_REQUIRED") == 1 and payload.get("retryable") is False, "unsafe conflict")
        require(len(payload["emitted_conflict_ids"]) == 1, "missing conflict receipt")


def check_cases(binary):
    n = 0
    with tempfile.TemporaryDirectory() as tmp:
        for case in cases():
            work = Path(tmp) / case.name
            work.mkdir()
            store = work / "store"
            known = seed(binary, store, case)
            with McpStdioClient(str(binary), str(store), sanitized_env(str(work)), 15, read_only=True) as client:
                ok, response, reason = client.call_tool("mem_project", dict(case.query, workspace_dir=str(work)))
                require(ok, reason)
                check_projection(case, response, known)
            n += 1
    require(n == 4 * len(FAMILIES), "incomplete case coverage")
    return dict(ok=True, mode="projection-contract", passed_count=n, total_count=n)


def decision(label):
    if label in (UNKNOWN, CONFLICT):
        return ("unknown" if label == UNKNOWN else "arbitrate"), []
    return "use", [label]


def to_row(case, arm, letter, memory, costs):
    require(letter in tuple("ABCD"), "expected a single model choice")
    expected, correct = decision(case.truth)
    action, chosen = decision(case.choices["ABCD".index(letter)])
    labels = {e.tag: e.value for e in case.events}
    injected = sorted(set(MARKER.findall(memory)))
    require(set(injected) <= set(labels), "foreign marker")
    return dict(case_id=case.name, arm=arm, action=action, values=chosen, expected=expected,
                expected_values=correct, relevant_ids=list(case.relevant), injected_ids=injected,
                stale_ids=list(case.stale_ids), stale_values=[labels[k] for k in case.stale_ids],
                bait_values=[case.bait] if case.bait else [], **costs)


def file_hash(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def benchmark(args):
    if __package__:
        from .codex_local import local_model, run_host
    else:
        from codex_local import local_model, run_host

    files = {name: getattr(args, name).resolve() for name in
             ("codex", "llama_server", "model", "candidate", "baseline", "evaluator")}
    hashes = {key: file_hash(path) for key, path in files.items()}
    require(hashes["baseline"] != hashes["candidate"], "baseline must be a distinct build")
    plan = list(cases())
    output = args.out.resolve()
    output.mkdir(mode=0o700)
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp) / "project"
        work.mkdir()
        env = sanitized_env(tmp)
        version = subprocess.check_output([files["codex"], "--version"], env=env, cwd=work,
                                          text=True, timeout=20).strip()
        fixture = digest([vars(c) | {"events": [vars(event) for event in c.events]} for c in plan])
        metadata = dict(arms=ARMS, fixture=fixture, version=version, sha256=hashes,
                        mode="codex-local-forced-lookup", native="preseeded-v2", sample="synthetic")
        (output / "manifest.json").write_text(json.dumps(metadata, indent=2))
        with (output / "rows.jsonl").open("x") as out, local_model(files["llama_server"], files["model"]) as model:
            for i, case in enumerate(plan):
                # Balance arm order, and use a fresh home and store for every observation.
                offset = i % len(ARMS)
                for arm in ARMS[offset:] + ARMS[:offset]:
                    mcp = None
                    if arm in ("norma", "v2_base"):
                        store = Path(tmp) / case.name / arm / "store"
                        store.parent.mkdir(parents=True)
                        binary = files["candidate" if arm == "norma" else "baseline"]
                        known = seed(binary, store, case, base=(arm == "v2_base"))
                        mcp = (binary, store)
                    (letter, memory, costs), payload = run_host(files["codex"], model, case, arm, work, mcp)
                    if arm == "norma":
                        check_projection(case, payload, known)
                    row = to_row(case, arm, letter, memory, costs)
                    rows.append(row)
                    out.write(json.dumps(row, sort_keys=True) + "\n")
                    out.flush()
                print(f"paired {i + 1}/{len(plan)} {case.name}", flush=True)
        require(len(rows) == len(plan) * len(ARMS), "incomplete paired run")
        report = native_score(files["evaluator"], ARMS, rows, env)
        report["by_family"] = {}
        for family in FAMILIES:
            part = [row for row in rows if row["case_id"].split("-")[0] == family]
            report["by_family"][family] = native_score(files["evaluator"], ARMS, part, env)["scores"]
        report["metadata"] = metadata
        report["rows_sha256"] = file_hash(output / "rows.jsonl")
        require(all(file_hash(path) == hashes[key] for key, path in files.items()), "input changed during run")
        (output / "report.json").write_text(json.dumps(report, indent=2))
        return dict(cases=report["cases"], scores=report["scores"], rows_sha256=report["rows_sha256"])


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--check", action="store_true", help="projection contracts only, no model or host")
    for flag in ("baseline", "evaluator", "codex", "llama-server", "model", "out"):
        parser.add_argument("--" + flag, type=Path)
    args = parser.parse_args()
    if args.check:
        print(json.dumps(check_cases(args.candidate.resolve())))
    else:
        for flag in ("baseline", "evaluator", "codex", "llama_server", "model", "out"):
            if getattr(args, flag) is None:
                parser.error(f"missing --{flag.replace('_', '-')}")
        print(json.dumps(benchmark(args)))


if __name__ == "__main__":
    main()
