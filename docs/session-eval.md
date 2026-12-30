# Transcript retrieval and concurrent clients · 长会话与负载评测

Run from the repository root after [building v2](source-preview.md). These checks use synthetic inputs in temporary stores. They need Python 3.11+ with SQLite FTS5. The load probe also reads Linux `/proc`. Neither check calls a model, opens a port or needs a personal store.

## Reproduce the local checks

```bash
python3 -B -m unittest -v scripts/memory_eval/test_retrieval.py
out=$(mktemp -d)
echo "$out"
python3 -B scripts/memory_eval/load_probe.py target/release/norma "$out/smoke.jsonl" --rounds 1 --seconds 1
```

The [seven transcript tests](../scripts/memory_eval/test_retrieval.py) run at L2. One replays six synthetic queries in both orders with two workers. Each input has 128 sessions and 256 turns. A distinct term occurs in session 117 (zero-based). All six expected sessions ranked first and were visible at 256, 512 and 1,200 tokens in both runs. This checks plumbing for short and long turns, UTF-8, date handling, blinding, ranking and rendering. It gives no estimate of answer quality or public benchmark performance.

### What counts as visible

- [Input preparation](../scripts/memory_eval/retrieval.py) removes sessions after the question time unless `--supplied-history` is explicitly requested. The two policies need separate runs. Opaque session handles are derived from input positions. The indexing step sees only the question, handles, timestamps, roles and messages. Original IDs, relevance flags and answer labels stay outside the store.
- For v2 the harness writes transcript parts with `mem_claim` in a disposable store, using one slot per part. Timestamp, role and text fit within 320 UTF-8 bytes. The uniform trust setting records the presence of a transcript line. The harness makes no judgement about the truth of a speaker's assertion.
- The harness reopens the store with CLI `project --json` using the last replay timestamp as `--as-of-ms`. This keeps an ISO date mentioned in the question from hiding newly replayed turns. Up to 256 ranked hits are mapped back through claim IDs and slots, deduplicated by session and limited to the first ten sessions. All three render budgets must agree on the ranking.
- `origins` counts matching lines in the delta block. V2 also reports `ranked_visible` for ranked claims whose full rendered line appears anywhere in the frame, including the prefix. An unrelated prefix entry cannot earn credit. Session coverage can still miss the particular answer span. [Conflict evidence](../scripts/memory_eval/conflict_evidence.py) separately compares retrieved lines with answer-bearing lines.
- The 0.4 path retains its original ingest, recall and compile commands. Compare equivalent metrics and input hashes. Keep the v2 full-frame metric separate from the older delta-only proxy.

### Optional registered corpus

Use only a locally available, authorized copy of the pinned LongMemEval-S input. The first step verifies the source digest and split. The unredacted inputs contain transcript text, so keep the temporary directory private. Use new output paths. An existing file causes prediction to stop.

```bash
: "${SOURCE:?set SOURCE to the registered LongMemEval-S JSON file}"
root=$(mktemp -d)
python3 -B scripts/memory_eval/retrieval.py prepare "$SOURCE" "$root"
for order in forward reverse; do
  flags=()
  if [[ "$order" == reverse ]]; then flags+=(--reverse); fi
  python3 -B scripts/memory_eval/retrieval.py predict target/release/norma \
    "$root/inputs" "$root/$order.jsonl" --workers 4 "${flags[@]}"
done
python3 -B scripts/memory_eval/score_long.py "$root/labels.json" \
  "$root/forward.jsonl" "$root/reverse.jsonl" "$root/score"
```

[Scoring](../scripts/memory_eval/score_long.py) additionally needs NumPy and the registered official `eval_utils.py` on the Python path. It verifies the module digest before importing it, compares both orders and checks the local metrics against the official function. The registered corpus and official scoring were not run in this local rehearsal.

## Multi-process load on Linux

```bash
out=$(mktemp -d)
echo "$out"
sha256sum target/release/norma > "$out/binary.txt"
python3 -B scripts/memory_eval/load_probe.py target/release/norma "$out/windows.jsonl"
jq -s '{windows:length, requests:map(.n)|add, ok:map(.ok)|add,
        writes:map(.writes.ok)|add, consistent:map(.consistent)|all}' "$out/windows.jsonl"
```

The [probe](../scripts/memory_eval/load_probe.py) runs five rounds in shuffled order. Each four-second window seeds a fresh shared store with 100 service locations and warms four independent stdio processes. Rates are scheduled across all clients combined. A writes 50% of the time, B writes 5% and C uses only read-only processes. Writes target unique slots. Reads check both the first hit and the value in the rendered frame. This exercises concurrent appends and reads of stable facts. See the [process tests](../scripts/test_client_consistency.py) for competing updates to the same slot.

Every process must agree on the final head. A fresh read-only process rechecks the head and claim count. A separate CLI export must reproduce the expected number of claims and the entire slot-to-value mapping. Setup, warm-up, inspection and export are excluded from the timed counts. Any missing response or inconsistency fails the run. Adjust `--clients`, `--rounds` and `--seconds` for separate experiments.

### Local observation · 2026-12-29 UTC

Linux x86-64, four available CPUs, shared host, v2 release build (executable SHA-256 starts with `56de9d1638aa`). All 45 windows passed after reopen. The 45,000 scheduled requests comprised 36,750 reads and 8,250 writes. There were no errors, timeouts or drops. Each cell below gives the **range of five window p99s** in milliseconds. Percentiles use nearest rank over successful requests and require at least 200 samples for p99. Values are rounded to two decimal places.

| Mode | Requests/s | Requests in 5 windows | Call p99 (ms) | Scheduled to finish p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| A | 50 | 1,000 | 6.56–16.26 | 6.82–16.39 |
| A | 200 | 4,000 | 4.76–12.59 | 4.96–13.04 |
| A | 500 | 10,000 | 6.35–15.01 | 6.67–19.47 |
| B | 50 | 1,000 | 4.30–6.12 | 4.41–6.23 |
| B | 200 | 4,000 | 3.71–4.84 | 3.79–5.39 |
| B | 500 | 10,000 | 3.45–6.28 | 3.65–8.89 |
| C | 50 | 1,000 | 2.15–3.78 | 2.51–6.44 |
| C | 200 | 4,000 | 2.01–6.91 | 2.65–8.25 |
| C | 500 | 10,000 | 2.14–3.35 | 2.62–3.80 |

`queue` measures lateness before a worker starts. A request over one second late is dropped. `roundtrip` includes the client and protocol. `scheduled` covers both queueing and the call. The slowest A/500 window recorded 10.41 ms queue p99 and 15.01 ms call p99. Quantiles cannot be added. One earlier run of the same workload on an intermediate build (executable SHA-256 starts with `845793a16f02`) also passed all 45 windows but reached 157.74 ms scheduled p99 for A/500. Its queue p99 was 147.84 ms. Different host conditions preclude attributing the change to the code. Per-client `VmHWM` values in KiB are separate high-water marks. These short windows do not establish sustained throughput or a production latency objective. [G08](development-plan.zh-CN.md#g08-连续样本) measures a different in-process workload.

本地合成长会话测试验证了来源、排序和正文可见性。四个进程共享临时库的 45 组测试全部通过，重新开库也没有漏写或重复。每秒 500 次请求且一半为写入时，部分窗口的排队时间明显增加。发布前应在独立主机上延长窗口，记录调度延迟、调用耗时、错误数和重启后的数据一致性。公开语料评分和真实模型调用尚未执行。
