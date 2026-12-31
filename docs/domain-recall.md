# Bilingual retrieval regression · 双语检索回归

The [probe](../scripts/memory_eval/domain_recall.py) uses two private, disposable spaces. Each has 16 target records, 16 related alternatives and 96 neutral distractors. The reader starts in a fresh, read-only MCP process. English documents use engineering slot names. Chinese documents use opaque slot keys and Chinese descriptions. All 48 positive queries have one expected claim ID. Eight unrelated prompts are tested in both spaces.

Run from the repository root after the [source build](../README.md#try-the-cli).

```bash
python3 -B -m scripts.memory_eval.domain_recall --check
python3 -B -m scripts.memory_eval.domain_recall --seed 202606 --bm25 --json > target/domain.json
jq '.modes, .total, .false_positives, .bm25, (.details[] | select(.outcome != "hit"))' target/domain.json
```

`--check` requires the expected claim to rank first and appear in the 256-token context for every positive prompt. Negative prompts must have no ranked hits, no rendered text, no emitted IDs and zero context tokens. Without this flag the command reports misses and can measure an earlier binary. To rebuild the reference revision in a temporary directory, use Blood 0.0.26 and a separate compiler database.

```bash
(
  set -euo pipefail
  base=$(mktemp -d)
  trap 'rm -rf -- "$base"' EXIT
  git archive d1410c5 | tar -x -C "$base"
  (cd "$base" && blood pkg fetch && blood --db "$base/db" build --frozen --release norma_cli.main -o "$base/norma")
  mkdir -p target
  python3 -B -m scripts.memory_eval.domain_recall --bin "$base/norma" --json > target/domain-before.json
  python3 -B scripts/memory_eval/state.py "$base/norma"
)
```

## Query-scoped projection · 当前 v2 对照

Use the same harness for both source builds. Pass `--bin` to select the freshly built CLI for each revision. Use `--check` on the candidate. The original `e9647dd` fails the new silence assertion, so use the reporting command above to see every error on that baseline.

| Synthetic retrieval, seed 202606 | First and visible | Nonempty negative prompts | Mean positive context estimate |
| --- | ---: | ---: | ---: |
| v2 at `e9647dd` | 48/48 | 16/16 | 210.29 tokens |
| Query-scoped v2 | 48/48 | 0/16 | 94.79 tokens |

Each build saw the same 48 questions and 16 negative probes in eight insertion orders (seeds 202606–202613). Rankings at position one and the counts of negative failures were stable. The original returned an unrelated prefix even with no ranked result. This estimate measures the rendered body. See [paired memory decisions](decision-eval.md) for measured model tokens and answer quality.

The optional `--bm25` reference uses SQLite 3.46.1 FTS5 with its default tokenizer and the [session harness's BM25 query](../scripts/memory_eval/retrieval.py). It indexes the same shuffled slots and values, excluding target labels. It found 0/48 at eight on the deliberately nonliteral and cross-language probes. It returned no hits on the 16 negatives and found 32/32 separate literal controls at eight. This small vocabulary regression set helped develop Norma's concept mappings. It favors those mappings and cannot measure general retrieval quality or answer the historical PersonaMem question. The lexical reference has no projection or model stage.

本组只检验双语改写、精确检索和空结果，使用的词表曾用于开发。八种顺序复用同一批题，不能据此推断公开问答成绩。历史版本的对照保留在下面。

## Earlier concept expansion · 历史词表对照

The left number uses the original v2 checkout at `d1410c5` with 184 built-in concepts. The right number uses the updated v2 tree with 199 concepts. Both report version 2.0.0. Reports include the executable SHA-256 and insertion seed. The only language resources are [the built-in tables](../packages/norma_core/concepts.blood).

| Query → evidence | Queries | First | Recall@5 | Found@8 | Ranked and visible | Mean tokens |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| English paraphrase → English | 16 | 7 → 16 | 10 → 16 | 10 → 16 | 10 → 16 | 180.81 → 194.44 |
| 中文 → English | 16 | 7 → 16 | 12 → 16 | 12 → 16 | 12 → 16 | 184.56 → 190.75 |
| English → 中文 | 16 | 7 → 16 | 11 → 16 | 11 → 16 | 10 → 16 | 225.94 → 245.44 |
| **Total** | **48** | **21 → 48** | **33 → 48** | **33 → 48** | **32 → 48** | **197.10 → 210.21** |

首条命中按领域拆分，前端从 0/12 到 12/12，数据工程从 4/12 到 12/12，可观测性从 7/12 到 12/12，网络从 10/12 到 12/12。16 次无答案查询的误召回从 2 次降到 0 次。新版本另以写入种子 8、19、67、98、1234、7362、99999 复测，48 个目标每次均排第一且在上下文中可见。

## Interpreting misses · 误差归因

- `missing_evidence` means the expected ID was absent even when the rank limit was expanded to the corpus size. The original run had 15 such cases. For example, “最大内容绘制目标” did not retrieve `vitals.lcp`. Complete Chinese phrases distinguish LCP from FCP without matching the shared ending alone.
- `below_top8` means the expanded hit list contained the answer. There were zero such cases. `outranked` means the answer was present in the top eight and visible, with a different item ahead of it. There were 11 such cases. For example, a cardinality question preferred the metric scrape interval.
- `context_clipped` takes precedence over `outranked`. The original English query about database change capture ranked its Chinese answer fourth and left it outside the rendered context. Budget and limit stayed at 256 tokens and eight hits. The updated run used 13.11 more tokens per frame on average.
- `false_positives` lists negative queries that returned any ranked hit. The original “小提琴课程” matched “小文件合并” through one character. Longer CJK runs now require more than a single shared character for a lexical match. Intentional one-character searches still work.

当前数据是为调试与回归而编写的小样本。每题只有一个目标，所以表中两种召回指标都按命中的题数统计。固定前缀可能展示其他全局事实，只有 `hits` 中的目标 ID 才算检索成功。样本参与了词表开发，不能据此推断公开数据集或陌生领域的准确率。没有加载外置词表、调用模型或衡量答案生成质量。历史公开分数见 [v0.4.3 评测](../README.zh-CN.md#复现实测结果)。

For additional controls, run `python3 -B -m unittest -v scripts/test_client_consistency.py`. These include same-name locations in two languages, a shared acronym, a negative rule with a redirect and a preference reversal across sessions. They do not contribute to the 48-query score. To isolate a regression, compare both binaries with the same seed and inspect the first mismatched row. The concept and query-token changes require no store conversion.

## State decisions and restart · 状态与重启回归

The [state suite](../scripts/memory_eval/state.py) uses the original 20 field families, seed 10813, six histories and three query forms. The fixture SHA-256 is `34f40eaaa46f2ebd0d6052f046c15d6dd700f9845023677dbee5639b2b4d3dfd`. Run the same current script with either binary. The earlier v2 checkout's script still called removed 0.4 tools.

```bash
python3 -B scripts/memory_eval/state.py target/release/norma --check --evaluator target/release/norma-eval
```

Supply a new output directory after the binary to retain detailed rows. The first pass uses a live writer and the second uses a fresh read-only process visiting spaces in reverse order. The 1,800 rows include 360 prompts under five policies. Three are deterministic or FTS5 controls. The two v2 policies use default projection and projection with evidence. They see the same 1,200-token budget and must both pass. No answer model is involved.

For v2, a matching conflict requires arbitration. A usable value needs the **first ranked claim** and a matching ID prefix, slot and value in the rendered text. Unrelated global prefix entries do not count as answers. Insufficient evidence, an empty ranking or a clipped target prompts abstention. For each target slot the test also looks for unmarked stale, shadowed and contested values from its history in the frame.

| Query form | Cases | Original v2 decisions | Updated v2 decisions | Correct abstentions |
| --- | ---: | ---: | ---: | ---: |
| Exact | 120 | 111 | 120 | 12 → 20 |
| English paraphrase | 120 | 71 | 120 | 6 → 20 |
| 中文 | 120 | 109 | 120 | 14 → 20 |

Both v2 policies had the same initial counts. Reopening the original store changed six ranked lists including scores and two of the decisions. Replacing a fact left its old terms in the live posting lists. For example, the question about messages waiting in line ranked mail delivery ahead of queue capacity until restart. The updated store removes obsolete postings and all 1,800 rows agree across the two passes.

A separate 512-token control tests 40 alternate phrasings against one record per field. Both revisions find 40/40 in the first five and 38/40 at rank one. “检索缓存多久更新” has `index.refresh` at rank two on the updated build. “执行器一次能跑多少作业” has `runner.concurrency` at rank two. Inspect `result.json` under `phrasings.missed_first` for these cases. This control scores ranked IDs only.

这些样本均参与了调试，不能作为盲测成绩。两种投影方式重复使用同一组 360 题。重启一致只表示同一库的输出可复现。回归时可对照两份二进制，用不带 `--check` 的命令保留错误行。先核对命中 ID、排名和全文，再分别排查词表、增量索引与预算裁剪。可独立回退匹配策略，无须改写磁盘记录。

## Interleaved writes and reads · 交错读写

Run the targeted regressions with the client suite above. To run a larger synthetic check, use the following command. It prints a JSON report and exits with a failure if any complete response differs. Add `--trials 1` for a quick check or `--bin /path/to/norma` to check another v2 build.

```bash
python3 -B -m scripts.memory_eval.restart_probe
```

The [mixed replay](../scripts/memory_eval/restart_probe.py) uses seed 838329. In each of 50 temporary stores a writer appends five batches of 28 observations, including replacements, forks, merges and references across slots. After every batch, a new read-only client issues the same 35 queries as the writer at 256 or 512 tokens. The default run makes 8,750 paired comparisons. These are repeated queries over changing histories. The probe checks equality of two views of the same store, including scores, conflicts, evidence and text. Two clients can agree on an incorrect answer, so the labelled tests above remain necessary.

On the default seed, two runs against `d1410c5` each found 6,062 differing responses in 8,750 comparisons. The updated binary had zero differences. Three additional 15-store runs with seeds 202606, 109 and 617 agreed on all 7,875 comparisons. The changed fields overlap. For example, a different ranked item can also change the context and its token estimate.

| Changed field | Original v2 | Updated v2 |
| --- | ---: | ---: |
| Any field | 6,062 | 0 |
| Ranked hits including channels and scores | 5,441 | 0 |
| Evidence | 4,500 | 0 |
| Full text | 1,459 | 0 |
| Token estimate | 1,232 | 0 |
| Conflict list | 250 | 0 |
| Prefix hash | 31 | 0 |

Each comparison uses the same stored IDs in both processes. Repeating a run creates fresh stores and wall-clock timestamps, so the seed fixes the operations and prompts while claim IDs can vary.

The [process suite](../scripts/test_client_consistency.py) also exercises specific failure cases that the random mix can miss.

- Start with two records under one subject, query, then append six. The earlier incremental graph kept edges weighted for smaller groups. Seven of eight queries gave different related hits or scores after reopening. Both paths now construct edges using the live group size and the same ordering. A second test uses 290 claims pointing to a single parent to exercise the traversal cap.
- Keep the existing limits while choosing candidates in a stable order. Tests use an empty query over 80 facts, 22 words with similar spellings, a two-letter query matching 527 records, and a prefix shared by 72 members of a set. Obsolete terms must leave the index when their last active document disappears.
- Apply ordering before limiting conflict, tentative, expired and explanation lists. The checks compare both the returned IDs and the corresponding rendered output when available.

这些检查比较同一临时库中已运行的写入进程和新开的只读进程。模型调用、公开语料评分与答案质量不在比较范围内。复测时请保留种子和二进制摘要，先比较命中及分数，再核对正文、冲突和证据。

## Native grading and script boundaries

The L2 and L3 state checks now run `norma-eval --score-memory FILE --json` on each full pass. [Blood](../packages/norma_eval/decisions.blood) grades exact actions, value sets and evidence coverage. [The Python harness](../scripts/memory_eval/scoring.py) compares every decision to the original reference. A disagreement fails the check. Running the state script without an evaluator retains the standalone reference path for historical builds.

A batch contains `arms` and `rows`. Every pair of case ID and arm must occur once and all arms must share the task labels. Only use synthetic fixture labels. A valid report includes row verdicts and counts by arm. A successful process exit means the batch was scored. Use the reported verdicts for quality gates. A missing denominator means the rate is undefined.

| Component | Decision | Reason |
| --- | --- | --- |
| Exact decision grading and paired metrics | Moved to Blood | Pure arithmetic and set operations can share the release evaluator and its property and unit tests. |
| Synthetic MCP clients, model drivers, replay, BM25 and AMB | Keep Python | They exercise external processes, third-party interfaces and SQLite. Moving them into product packages would expand their capabilities or lose an independent control. |
| CI, packaging, checksums and lock verification | Keep Shell and Python | These must still run before a working Blood compiler or a verified Norma binary is available. |
| Product logic | Keep Blood | All five packages retain their capability lists and locked dependencies. |
