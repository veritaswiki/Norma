"""Compare a live writer with a fresh v2 reader after interleaved updates."""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import random
import tempfile

from .eval_mcp_tool_calling import DEFAULT_BIN, McpStdioClient, sanitized_env, validate_binary
from .scoring import require

SEED = 838329
BATCHES = 5
WRITES = 28
SUBJECTS = ("orchard", "geo", "flower", "kube", "server", "job", "relay", "garden")
WORDS = ("hydrology", "tangerine", "紫罗兰", "landscape", "camellia", "quartzite", "queue",
         "port", "gateway", "数据血缘", "deploy", "jobrunner", "process", "watermark", "允许迟到")
QUERIES = WORDS + ("server", "", "flower", "job", "violet", "deploy upstream", "delivery",
                   "jobrunr", "ldap", "geo.orchard", "proxy", "archive", "case", "router", "edge",
                   "server.5", "garden", "policy", "批处理", "quartziteX")


def call(client, tool, **args):
    ok, result, _ = client.call_tool(tool, {"space": "default", **args})
    require(ok, f"{tool} failed")
    return result


def write_batch(writer, tips, rng, batch):
    for i in range(WRITES):
        subject = rng.choice(SUBJECTS)
        field = rng.choice(WORDS + (str(i), f"plant{i}", f"entry{i}"))
        slot = f"{subject}.{field}"
        value = f"{rng.choice(WORDS)} {batch * WRITES + i} anchor.{rng.randrange(12)}"
        # Mix independent observations with replacements, merges and
        # cross-slot references. Only use IDs returned by this writer.
        causes = []
        if slot in tips and rng.random() < 0.8:
            causes = tips[slot]
        elif rng.random() < 0.05 and tips and slot not in tips:
            causes = [rng.choice(list(tips.values()))[0]]
        claim = call(writer, "mem_claim", slot=slot, value=value, causes=causes,
                     trust="verified", source_role="observation", evidence="test:restart")["claim"]
        tips[slot] = [x for x in tips.get(slot, []) if x not in causes] + [claim["id"]]


def evaluate(binary, trials=50, seed=SEED):
    require(trials > 0, "expected at least one trial")
    rng = random.Random(seed)
    fields, examples = Counter(), []
    changed = 0
    with tempfile.TemporaryDirectory() as root:
        version = validate_binary(binary, sanitized_env(root), 10)
        require(version.startswith("norma 2."), "requires Norma v2")
    for trial in range(trials):
        with tempfile.TemporaryDirectory(prefix="norma-restart-") as root:
            env, store = sanitized_env(root), str(Path(root) / "store")
            tips = {}
            with McpStdioClient(binary, store, env, 10) as writer:
                for batch in range(BATCHES):
                    write_batch(writer, tips, rng, batch)
                    with McpStdioClient(binary, store, env, 10, read_only=True) as reader:
                        for query in QUERIES:
                            args = dict(query=query, limit=12, max_tokens=rng.choice((256, 512)),
                                        include_evidence=True)
                            live = call(writer, "mem_project", **args)
                            fresh = call(reader, "mem_project", **args)
                            if live == fresh:
                                continue
                            diff = sorted(k for k in live.keys() | fresh.keys()
                                          if k not in live or k not in fresh or live[k] != fresh[k])
                            changed += 1
                            fields.update(diff)
                            if len(examples) < 8:
                                examples.append(dict(trial=trial, batch=batch, fields=diff, **args))
    return dict(ok=changed == 0, version=version, binary_sha256=hashlib.sha256(Path(binary).read_bytes()).hexdigest(),
                seed=seed, trials=trials, writes=trials * BATCHES * WRITES, reopens=trials * BATCHES,
                comparisons=trials * BATCHES * len(QUERIES), changed=changed, differing_fields=fields,
                examples=examples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=DEFAULT_BIN)
    parser.add_argument("--trials", type=int, default=50)
    parser.add_argument("--seed", type=int, default=SEED)
    args = parser.parse_args()
    report = evaluate(str(args.bin.resolve()), args.trials, args.seed)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return int(not report["ok"])


if __name__ == "__main__":
    raise SystemExit(main())
