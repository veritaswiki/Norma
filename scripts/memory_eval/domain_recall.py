"""Reproducible bilingual retrieval probe over disposable stdio MCP stores.

Require both native ranking and visible evidence. Negative queries also
verify the entire rendered projection, including its injection receipt.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import random
import sqlite3
import tempfile
from typing import NamedTuple

from .eval_mcp_tool_calling import DEFAULT_BIN, EvalError, McpStdioClient, sanitized_env, validate_binary
from .retrieval import bm25

SEED = 202606
BUDGET = 256
K = 8


class Case(NamedTuple):
    domain: str
    slot: str
    answer: str
    paraphrase: str
    chinese: str
    neighbor: str
    neighbor_zh: str


# Each target has a close neighbor. Chinese documents have opaque keys so an
# English query cannot match the original slot via a literal or prefix match.
CASES = (
    Case("observability", "tracing.sampling", "5 percent",
         "How often do we record distributed spans?", "链路追踪的采样比例",
         "tracing.exporter", "链路追踪导出器"),
    Case("observability", "pager.silence", "15 minutes",
         "How long can on-call alerts be muted?", "值班告警静默时长",
         "pager.escalation", "值班告警升级"),
    Case("observability", "metrics.cardinality", "1200",
         "What is the bound on distinct label combinations?", "监控指标的标签基数上限",
         "metrics.scrape_interval", "监控指标抓取周期"),
    Case("observability", "slo.error_budget", "43 minutes",
         "How much downtime allowance do we have?", "服务目标的错误预算",
         "slo.availability", "服务目标可用性"),
    Case("networking", "resolver.ttl", "300 seconds",
         "When do cached DNS answers expire?", "域名解析记录的生存时间",
         "resolver.nameserver", "域名解析服务器"),
    Case("networking", "tunnel.mtu", "1420 bytes",
         "What maximum transmission unit does the VPN use?", "隧道最大传输单元",
         "tunnel.endpoint", "隧道端点"),
    Case("networking", "tcp.keepalive", "30 seconds",
         "How frequently are idle connections probed?", "传输连接的保活探测间隔",
         "tcp.retransmission", "传输连接重传次数"),
    Case("networking", "gateway.packet_loss", "0.2 percent",
         "What fraction of datagrams are dropped at the edge?", "网关丢包率",
         "gateway.latency", "网关延迟"),
    Case("frontend", "ssr.hydration", "deferred",
         "When is server-rendered markup made interactive?", "服务端渲染后的水合时机",
         "ssr.streaming", "服务端流式渲染"),
    Case("frontend", "vitals.lcp", "2.4 seconds",
         "What is the largest contentful paint target?", "最大内容绘制目标",
         "vitals.fcp", "首次内容绘制"),
    Case("frontend", "vitals.cls", "0.08",
         "What is our cumulative layout shift limit?", "累积布局偏移上限",
         "vitals.inp", "交互到下次绘制"),
    Case("frontend", "bundle.tree_shaking", "enabled",
         "Does the bundler eliminate dead code?", "打包时移除未使用代码",
         "bundle.minification", "打包代码压缩"),
    Case("data", "warehouse.cdc", "log based",
         "How do we capture database changes?", "数仓变更数据捕获方式",
         "warehouse.snapshot", "数仓全量快照"),
    Case("data", "stream.watermark", "10 minutes",
         "What lateness allowance applies to events?", "流处理事件时间水位线",
         "stream.checkpoint", "流处理检查点"),
    Case("data", "lake.compaction", "nightly",
         "When do we merge small files?", "数据湖小文件合并周期",
         "lake.partitioning", "数据湖分区方式"),
    Case("data", "pipeline.lineage", "column level",
         "How is data provenance recorded?", "数据管道的血缘追溯粒度",
         "pipeline.schedule", "数据管道调度频率"),
)
# Held apart from ranking errors. None of the following has an answer.
NEGATIVES = ("violin lessons", "orchid fertilizer", "porcelain teapot", "lunar eclipse",
             "小提琴课程", "兰花施肥", "陶瓷茶壶", "月食观测")
NOISE_COUNT = 96


def call(client, tool, **args):
    ok, result, message = client.call_tool(tool, args)
    if not ok:
        raise EvalError("tool_failed", f"{tool} failed: {message}")
    return result


def corpus_rows(language, seed):
    corpus = []
    for i, case in enumerate(CASES):
        if language == "en":
            corpus.extend([(case.slot, case.answer, case.slot), (case.neighbor, "configured", None)])
        else:
            corpus.extend([(f"item{2*i}.note", f"{case.chinese} {case.answer}", case.slot),
                           (f"item{2*i+1}.note", case.neighbor_zh, None)])
    corpus.extend((f"widget{i}.option{i}", f"marker{500+i}", None) for i in range(NOISE_COUNT))
    random.Random(seed).shuffle(corpus)
    return corpus


def load_corpus(client, language, seed):
    targets = {}
    # Older baselines predate the source field. Discover the contract before
    # writing, never retry failed writes with weaker trust requirements.
    schema = next(t["inputSchema"] for t in client.list_tools() if t["name"] == "mem_claim")
    role = {"source_role": "observation"} if "source_role" in schema["properties"] else {}
    for slot, value, key in corpus_rows(language, seed):
        claim = call(client, "mem_claim", space=language, slot=slot, value=value,
                     trust="verified", evidence="test:domain", **role)["claim"]
        if key is not None:
            targets[key] = (slot, claim["id"])
    return targets


def measure(client, language, case, query, target):
    slot, claim_id = target
    args = dict(space=language, query=query, max_tokens=BUDGET)
    frame = call(client, "mem_project", **args, limit=K)
    hits = frame["hits"]
    rank = next((i for i, h in enumerate(hits, 1) if h["id"] == claim_id), None)
    visible = f"] {slot} = " in frame["full_text"]
    if frame["tokens_used"] > BUDGET or len(hits) > K:
        raise EvalError("budget_exceeded")
    outcome = "hit"
    if rank is None:
        expanded = call(client, "mem_project", **args, limit=2 * len(CASES) + NOISE_COUNT)
        ranked = any(h["id"] == claim_id for h in expanded["hits"])
        outcome = "below_top8" if ranked else "missing_evidence"
    elif not visible:
        outcome = "context_clipped"
    elif rank > 1:
        outcome = "outranked"
    return dict(domain=case.domain, case=case.slot, query=query, rank=rank, visible=visible,
                tokens=frame["tokens_used"], outcome=outcome,
                first=hits[0]["slot"] if hits else None, channels=hits[0]["channels"] if hits else [])


def summarize(rows):
    return {"queries": len(rows), "top1": sum(r["rank"] == 1 for r in rows),
            "recall@5": sum(r["rank"] is not None and r["rank"] <= 5 for r in rows),
            "found@8": sum(r["rank"] is not None for r in rows),
            "visible_hits": sum(r["rank"] is not None and r["visible"] for r in rows),
            "wrong_first": sum(r["first"] is not None and r["rank"] != 1 for r in rows),
            "mean_tokens": round(sum(r["tokens"] for r in rows) / len(rows), 2)}


def lexical_reference(rows, seed):
    """Use only the text seen by the two engines. Never index the answer key."""
    modes, negatives, controls = {}, [], []
    for lang in ("en", "zh"):
        corpus = corpus_rows(lang, seed)
        db = sqlite3.connect(":memory:")
        try:
            db.execute("CREATE VIRTUAL TABLE docs USING fts5(body)")
            db.executemany("INSERT INTO docs VALUES (?)", ((f"{s} {v}",) for s, v, _ in corpus))
            # This stress set intentionally has little lexical overlap.
            # Check the index with literal probes outside the scored set.
            for case in CASES:
                literal = case.slot if lang == "en" else case.chinese
                matches = bm25(db, literal, limit=K)
                controls.append(any(corpus[n][2] == case.slot for n in matches))
            for row in rows:
                if row["space"] != lang:
                    continue
                ids = bm25(db, row["query"], limit=K)
                rank = next((i for i, n in enumerate(ids, 1) if corpus[n][2] == row["case"]), None)
                modes.setdefault(row["mode"], []).append(rank)
            for query in NEGATIVES:
                if bm25(db, query, limit=K):
                    negatives.append(dict(space=lang, query=query))
        finally:
            db.close()

    def counts(ranks):
        return dict(queries=len(ranks), top1=ranks.count(1),
                    **{"recall@5": sum(r is not None and r <= 5 for r in ranks),
                       "found@8": sum(r is not None for r in ranks)})

    return dict(sqlite=sqlite3.sqlite_version, modes={k: counts(v) for k, v in modes.items()},
                total=counts([r for ranks in modes.values() for r in ranks]),
                literal_controls=len(controls), literal_found=sum(controls),
                negative_queries=2 * len(NEGATIVES), negative_hits=negatives)


def evaluate(binary, seed=SEED):
    rows, false_positives = [], []
    with tempfile.TemporaryDirectory(prefix="norma-domain-") as root:
        env = sanitized_env(root)
        version = validate_binary(binary, env, 10)
        store = str(Path(root) / "store")
        with McpStdioClient(binary, store, env, 10) as client:
            targets = {lang: load_corpus(client, lang, seed) for lang in ("en", "zh")}
        with McpStdioClient(binary, store, env, 10, read_only=True) as client:
            for mode, lang in (("paraphrase", "en"), ("zh_to_en", "en"), ("en_to_zh", "zh")):
                for case in CASES:
                    query = case.chinese if mode == "zh_to_en" else case.paraphrase
                    row = measure(client, lang, case, query, targets[lang][case.slot])
                    rows.append(dict(mode=mode, space=lang, **row))
            for lang in targets:
                for query in NEGATIVES:
                    frame = call(client, "mem_project", space=lang, query=query, limit=K, max_tokens=BUDGET)
                    if (frame["hits"] or frame["full_text"] or frame["tokens_used"] or
                            frame.get("emitted_claim_ids") or frame.get("emitted_conflict_ids")):
                        first = frame["hits"][0]["slot"] if frame["hits"] else "unranked context"
                        false_positives.append(dict(space=lang, query=query, first=first))
    modes = {mode: summarize([r for r in rows if r["mode"] == mode]) for mode in sorted({r["mode"] for r in rows})}
    passed = sum(r["outcome"] == "hit" for r in rows) + 2 * len(NEGATIVES) - len(false_positives)
    count = len(rows) + 2 * len(NEGATIVES)
    return dict(ok=passed == count, passed_count=passed, total_count=count, version=version,
                binary_sha256=hashlib.sha256(Path(binary).read_bytes()).hexdigest(),
                seed=seed, budget=BUDGET, docs_per_space=2 * len(CASES) + NOISE_COUNT,
                modes=modes, total=summarize(rows), negative_queries=2 * len(NEGATIVES),
                false_positives=false_positives, details=rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=DEFAULT_BIN)
    parser.add_argument("--seed", type=int, default=SEED, help="corpus insertion order")
    parser.add_argument("--check", action="store_true", help="fail on a missing first or visible target or any non-silent negative")
    parser.add_argument("--bm25", action="store_true", help="also rank the same documents with SQLite FTS5 (retrieval only)")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    result = evaluate(str(args.bin.resolve()), args.seed)
    if args.bm25:
        result["bm25"] = lexical_reference(result["details"], args.seed)
    if args.json:
        print(json.dumps(result, ensure_ascii=False, indent=2))
    else:
        for mode, scores in result["modes"].items():
            print(mode, scores)
        for row in result["details"]:
            if row["outcome"] != "hit":
                print(row["mode"], row["case"], row["outcome"], row["rank"], row["first"])
        print("False positives", result["false_positives"])
        if args.bm25:
            print("SQLite BM25", result["bm25"])
    return int(args.check and not result["ok"])


if __name__ == "__main__":
    raise SystemExit(main())
