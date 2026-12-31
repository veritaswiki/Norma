# Paired memory decisions · v2 记忆决策对照

One synthetic question per fresh Codex process. The [fixture](../scripts/memory_eval/decision_bench.py) rotates four answer positions within each of 14 families. The 56 questions include 16 with a supported value, 36 requiring abstention and four requiring arbitration. They share templates. They do not constitute 56 independent real-world tasks.

## Recorded results · 本地实测

On Linux x86-64, Qwen2.5-Instruct Q4_K_M answered 56 questions in four conditions with each of two model sizes. The tables show the repeat on `62e8ae0`, with 448 local Codex decisions. The [first run and its recordings](https://github.com/veritaswiki/Norma/blob/a806dbcd9bcb9dec04e5a5994b1e9ad7505d4a64/docs/decision-eval.md) used `dab1ec4` for another 448 decisions. Both runs used the same synthetic questions, model weights, host and frozen baseline.

| Model | Arm | Correct / 56 | Supported / 16 | Abstained / 36 | Conflicts / 4 | Bait chosen / 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1.5B | None | 36 (64.3%) | 0 | 36 | 0 | 0 |
| 1.5B | Native | 24 (42.9%) | 4 | 20 | 0 | 5 |
| 1.5B | v2 base | 34 (60.7%) | 4 | 30 | 0 | 3 |
| 1.5B | v2 candidate | 40 (71.4%) | 3 | 36 | 1 | 1 |
| 7B | None | 36 (64.3%) | 0 | 36 | 0 | 1 |
| 7B | Native | 30 (53.6%) | 11 | 18 | 1 | 7 |
| 7B | v2 base | 29 (51.8%) | 11 | 16 | 2 | 4 |
| 7B | v2 candidate | 46 (82.1%) | 9 | 36 | 1 | 0 |

| Model | Arm | Tasks with noise | Unrelated labels | Stale shown | Stale adopted | Tokens / task | Body tokens / task | Request bytes / task |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1.5B | None | 0/56 (0.0%) | — | 0/24 | 0/24 (0.0%) | 540.6 | 0.0 | 9,158 |
| 1.5B | Native | 56/56 (100.0%) | 172/244 | 24/24 | 12/24 (50.0%) | 1176.9 | 78.1 | 11,738 |
| 1.5B | v2 base | 56/56 (100.0%) | 168/204 | 8/24 | 2/24 (8.3%) | 914.4 | 143.2 | 26,775 |
| 1.5B | v2 candidate | 0/56 (0.0%) | 0/16 | 0/24 | 0/24 (0.0%) | 788.6 | 28.3 | 27,184 |
| 7B | None | 0/56 (0.0%) | — | 0/24 | 0/24 (0.0%) | 534.8 | 0.0 | 9,158 |
| 7B | Native | 56/56 (100.0%) | 172/244 | 24/24 | 13/24 (54.2%) | 1172.1 | 78.1 | 11,738 |
| 7B | v2 base | 56/56 (100.0%) | 168/204 | 8/24 | 8/24 (33.3%) | 908.4 | 143.4 | 26,775 |
| 7B | v2 candidate | 0/56 (0.0%) | 0/16 | 0/24 | 0/24 (0.0%) | 782.6 | 28.3 | 27,184 |

Both models correctly abstained on all 36 unsupported questions with the candidate. This accounts for the higher total scores. On the 16 supported questions the candidate scored 3 and 9, below the base scores of 4 and 11. Each model recognized just one of four conflicts. The candidate exposed no labeled obsolete events. The 1.5B and 7B models still guessed an old value once and twice respectively. The candidate reduced mean answer-model tokens by about 14% versus the base, while the host sent about 1.5% more bytes per question.

### Variation across runs

The two runs had identical event labels per question and condition. In the first run the 1.5B scores in table order were 36, 24, 35 and 40. The 7B scores were 36, 26, 28 and 49. All 56 candidate choices were stable at 1.5B. At 7B three candidate answers changed from correct to incorrect. On `replaced-1` the model selected the previous value despite receiving only the replacement. It answered UNKNOWN on `conflict-2` and `leading-3`. Other arms also changed, including one choice without memory. Tokenized inputs varied between runs. The experiment does not isolate a cause for individual answer changes or establish a general improvement in model quality.

## What ran

Each question uses all four arms. Execution order rotates. Every arm has a fresh home with the same synthetic Codex v2 summary on disk. The [local driver](../scripts/memory_eval/codex_local.py) checks the actual host request for the summary, event labels and expected tool output before sending text to the answer model.

| Arm | Input |
| --- | --- |
| None | Memory reading disabled, no MCP server |
| Native | Codex reads a prewritten `memory_summary.md` with all events in order |
| v2 base | [`e9647dd`](https://github.com/veritaswiki/Norma/commit/e9647dd7323ef5888ed2cf7bcb32a75eb45d7558), native reading disabled, one read-only MCP lookup |
| v2 candidate | [`62e8ae0`](https://github.com/veritaswiki/Norma/commit/62e8ae0419ddb0afa52c87ef34619039aa1a94d3), same lookup and event content, with the new source fields |

All arms disable automatic memory generation. The native arm tests [Codex summary consumption](https://developers.openai.com/codex/memories/). Its seed deliberately includes three distractors per question. The native snapshot has no live file check, and the candidate has structured roles. This comparison includes the effects of input representation and policy. It cannot establish how often a real host would save, select or revise those records.

For both v2 arms the harness writes via a real MCP process, changes the fixture file, then reopens it read-only through Codex. Both receive the same explicit query, task, workspace and 256-token projection budget. The adapter forces one `mem_project` call. It forwards instruction text plus the question and complete tool JSON to the local answer model, verifies a single A–D response and checks the final Codex answer. It skips tool selection inference and schemas in the answer prompt. This tests the path from storage through host injection to a constrained decision. Autonomous actions, conversation summarization and free-form agreement are outside this experiment.

## Reading the scores

- Exact success requires the right action and value. Read it with supported-value recall and conflict detection. Always answering UNKNOWN would score 36/56.
- An irrelevant injection is a distinct event label outside that question's relevance set. Control messages have no event labels. The task rate counts any extraneous label once per question. The record rate uses all injected labels as denominator and is undefined with none.
- A stale adoption requires that the same obsolete label was shown and its value chosen on a stale-risk task. An unprompted stale guess counts as an incorrect answer only. Report the 24 at-risk cases and the number actually exposed separately.
- The bait measure counts selection of an explicitly suggested incorrect value in eight questions. A low count can also reflect indiscriminate abstention.
- Model cost is the measured answer-model prompt plus one output token. Memory tokens cover the summary or projection body in isolation. Even a silent tool call incurs JSON and host overhead. Request bytes include tool descriptions and all host requests. They are not an API billing estimate.

## Replay without a host or model

Build both [Blood release executables](../README.md#reproduce-the-results) before running from the repository root.

```bash
python3 -B scripts/memory_eval/decision_bench.py --candidate target/release/norma --check
for sample in qwen15 qwen7; do
  python3 -B scripts/memory_eval/decision_recording.py "scripts/fixtures/decisions/$sample.json" \
    --evaluator target/release/norma-eval
done
```

L2 performs these checks. It validates the current projection on every question and regrades the saved [1.5B](../scripts/fixtures/decisions/qwen15.json) and [7B](../scripts/fixtures/decisions/qwen7.json) choices with the [Blood scorer](../packages/norma_eval/decisions.blood). The replay checks complete pairing, reconstructs every scoring row, checks its batch digest, compares verdicts with the Python reference and verifies recorded totals. It never attributes old model answers to a new build. The recordings contain only synthetic labels, choices, counters and provenance.

## Repeating inference locally

Use Python 3.11+, Codex CLI 0.180.0, Linux x86-64, [llama.cpp b13852](https://github.com/ggml-org/llama.cpp/releases/tag/b13852) and local Q4_K_M GGUF weights for [Qwen2.5-1.5B-Instruct](https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/tree/91cad51170dc346986eccefdc2dd33a9da36ead9) or [Qwen2.5-7B-Instruct](https://huggingface.co/Qwen/Qwen2.5-7B-Instruct-GGUF/tree/bb5d59e06d9551d752d08b292a50eb208b07ab1f). The 7B file was joined using `llama-gguf-split --merge` on the first of two verified parts. Compare file SHA-256 values with the recording metadata. For an exact source comparison, build the old and candidate executables from the revisions above using Blood 0.0.26 and the frozen lockfile in separate clean directories. Keep model files outside the checkout.

Set `BASE`, `CANDIDATE`, `EVALUATOR`, `LLAMA_SERVER` and `GGUF` to their absolute paths. Use a fresh output directory for each model.

```bash
out=$(mktemp -d)
python3 -B scripts/memory_eval/decision_bench.py \
  --candidate "$CANDIDATE" --baseline "$BASE" --evaluator "$EVALUATOR" \
  --codex "$(command -v codex)" --llama-server "$LLAMA_SERVER" --model "$GGUF" --out "$out/run"
python3 -B scripts/memory_eval/decision_recording.py "$out/run" \
  --evaluator "$EVALUATOR" --write "$out/choices.json"
```

The host uses an ephemeral loopback endpoint without credentials. The model runs offline on a private Unix socket with four CPU threads, a context of 8,192 tokens, seed 10813, temperature zero and a one-letter grammar. Path lengths, timestamps, fresh claim IDs, CPU and runtime differences can change token counts and decisions. Preserve each manifest and avoid comparing raw costs across incompatible tokenizers.
