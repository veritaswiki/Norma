# Norma AMB Adapter (`packaging/amb-adapter`)

Standalone fair evaluation adapter for Agent Memory Benchmark (AMB) backed by Norma v2 MCP over stdio (`mem_claim` / `mem_project`). Zero third-party Python dependencies; zero AMB logic in `norma_core` or `norma_store`.

## Fairness & Reliability Contract

1. **Strict fair default (`NORMA_AMB_RETURN_RAW=0`)**: `SearchResult.raw_response` is always `None` by default, with no implicit fallback to raw projected `NORM/2` text.
2. **Timeline preservation under budget (`<= 4,400` tokens default, `16,384` max)**: `format_document_content` and `pack_documents_to_budget` prepend `[YYYY-MM-DD]` on the first line of each returned `Document.content` whenever a document timestamp is available, without leaking `raw_response`.
3. **32-item JSON-RPC 2.0 batching & zero `stderr=PIPE` 64 KiB deadlock**: `NormaMcpProcess` batches up to 32 `mem_claim` tool calls per NDJSON line (`< 220 KiB`) over `norma --data-dir <dir> mcp --durability bulk`, redirects child stderr to `<work_dir>/serve.stderr.log` on disk, and removes it automatically on `close()`.
4. **JSONL Receipt Contract**: `ReceiptWriter` and `QuestionReceipt` record per-question `dataset_snapshot_hash`, `question_index`, `model_version`, `prompt_version`, `gate_config` (G0–G3), `raw_response_is_none`, itemized tokens (`retrieval`/`prompt`/`completion`/`total`), `latency_ms`, `error_count`, and `retry_count`. `summarize_jsonl` aggregates `latency_p50_ms`, `latency_p95_ms`, token totals, and error/retry counts.

## Verification

```bash
NORMA_BIN=target/release/norma python3 -B -m unittest discover -s packaging/amb-adapter -p "test_*.py" -v
python3 -B scripts/check-python-hygiene.py --self-test && python3 -B scripts/check-python-hygiene.py
```
