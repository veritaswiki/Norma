"""Store only synthetic choices and counters. Rebuild full scoring inputs without client logs."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import tempfile

if __package__:
    from .decision_bench import ARMS, cases, decision, digest, native_score, require, sanitized_env, to_row
else:
    from decision_bench import ARMS, cases, decision, digest, native_score, require, sanitized_env, to_row


COSTS = ("input_tokens", "output_tokens", "memory_tokens", "requests", "wire_bytes")
COLUMNS = ("case", "arm", "letter", "labels", *COSTS)


def canonical(rows):
    return "".join(json.dumps(row, sort_keys=True) + "\n" for row in rows).encode()


def compact(folder):
    report = json.loads((folder / "report.json").read_text())
    raw = (folder / "rows.jsonl").read_bytes()
    require(hashlib.sha256(raw).hexdigest() == report["rows_sha256"], "source checksum mismatch")
    index = {case.name: case for case in cases()}
    packed = []
    for line in raw.splitlines():
        row = json.loads(line)
        c = index[row["case_id"]]
        matches = [key for key, label in zip("ABCD", c.choices, strict=True)
                   if decision(label) == (row["action"], row["values"])]
        require(len(matches) == 1, "non-unique choice")
        packed.append([c.name, row["arm"], matches[0], row["injected_ids"], *(row[k] for k in COSTS)])
    metadata = json.loads((folder / "manifest.json").read_text())
    require(metadata == report["metadata"], "run metadata mismatch")
    return dict(metadata=metadata, rows_sha256=report["rows_sha256"], columns=list(COLUMNS),
                scores=report["scores"], decisions=packed)


def restore(record):
    items = list(cases())
    meta = record["metadata"]
    require(set(meta) == {"mode", "native", "sample", "arms", "fixture", "version", "sha256"}
            and meta["mode"] == "codex-local-forced-lookup" and meta["sample"] == "synthetic"
            and meta["native"] == "preseeded-v2", "wrong protocol")
    require(re.fullmatch(r"codex-cli [0-9]+\.[0-9]+\.[0-9]+", meta["version"]), "unexpected host version")
    hashes = meta["sha256"]
    require(set(hashes) == {"model", "codex", "baseline", "candidate", "llama_server", "evaluator"}
            and all(re.fullmatch("[a-f0-9]{64}", digest) for digest in hashes.values())
            and hashes["candidate"] != hashes["baseline"], "missing or invalid provenance")
    require(meta["arms"] == list(ARMS) and record["columns"] == list(COLUMNS), "unknown recording format")
    fixture = digest([vars(c) | {"events": [vars(event) for event in c.events]} for c in items])
    require(fixture == meta["fixture"], "fixture differs from recorded run")
    index = {case.name: case for case in items}
    remaining = {(c.name, arm) for c in items for arm in ARMS}
    rows = []
    for case_id, arm, letter, labels, *counts in record["decisions"]:
        require((case_id, arm) in remaining, "duplicate or unknown observation")
        remaining.remove((case_id, arm))
        case = index[case_id]
        require(all(type(n) is int and n >= 0 for n in counts), "invalid cost")
        require(labels == sorted(set(labels)), "invalid memory labels")
        require(set(labels) <= {e.tag for e in case.events}, "unknown label")
        costs = dict(zip(COSTS, counts, strict=True))
        require(costs["input_tokens"] > 0 and costs["output_tokens"] == 1, "missing token counts")
        require(costs["requests"] == 1 + int(arm in ("norma", "v2_base")), "unexpected request count")
        if arm == "none":
            require(not labels and costs["memory_tokens"] == 0, "control saw memory")
        if arm == "native":
            require(labels == sorted(e.tag for e in case.events), "host summary missing")
        if arm == "norma":
            require(labels == list(case.shown), "unexpected candidate records")
        memory = " ".join(f"[{tag}]" for tag in labels)
        rows.append(to_row(case, arm, letter, memory, costs))
    require(not remaining, "incomplete recording")
    require(hashlib.sha256(canonical(rows)).hexdigest() == record["rows_sha256"], "row checksum mismatch")
    return rows


def replay(evaluator, record):
    rows = restore(record)
    with tempfile.TemporaryDirectory() as d:
        report = native_score(evaluator, ARMS, rows, sanitized_env(d))
    require(report["scores"] == record["scores"], "recorded totals do not match native replay")
    return dict(ok=True, cases=report["cases"], scores=report["scores"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="compact JSON, or a run directory for --write")
    parser.add_argument("--evaluator", required=True, type=Path)
    parser.add_argument("--write", type=Path, help="new synthetic recording, never overwrite")
    args = parser.parse_args()
    record = compact(args.source) if args.write else json.loads(args.source.read_text())
    report = replay(args.evaluator, record)
    if args.write:
        decisions = record.pop("decisions")
        with args.write.open("x", encoding="utf-8") as out:
            out.write(json.dumps(record, indent=2)[:-2] + ',\n  "decisions": [\n    ')
            out.write(",\n    ".join(json.dumps(x) for x in decisions))
            out.write("\n  ]\n}\n")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
