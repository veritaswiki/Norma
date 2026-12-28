# Norma roadmap

The [source preview](docs/source-preview.md) already lets agents replace facts, flag conflicts and compile local context. The next questions concern how reliably those behaviors hold across clients, restarts and different inputs. These are proposed priorities, with no scheduled release dates.

## Next milestones after 0.4.4

[中文开发计划与验收标准](docs/development-plan.zh-CN.md)

1. **Client consistency.** Exercise the same stale read, supersession and restart through the CLI and MCP. Test the active value and conflict group, including the expired frame case. Document a verified recovery sequence.
2. **Upgrade safety.** Extend the synthetic 0.4.2 storage matrix with a 0.4.4 snapshot. Test both Linux I/O backends and read-only attachment. Repeat G08 on an idle host and report each latency and memory result, including any misses. Record reproducible Linux and Apple Silicon release checks separately.
3. **Retrieval quality.** Separate missing evidence, ranking errors and budget truncation in preference and multi-session examples. Compare paired English and Chinese queries with and without the optional lexicon. Keep the frozen 0.4.3 scores as a historical reference.

## Existing work and acceptance criteria

| Priority | What would count as progress |
| --- | --- |
| Make client updates easier to verify | Publish matching CLI and MCP examples for a stale read, a process restart and a confirmed replacement. Check the conflict group and final active value in each case. |
| Document storage compatibility | Test a disposable snapshot against each proposed format change. Record which versions can reopen it and when a rebuild is required. *(In progress: a frozen synthetic `v0.4.2` snapshot and compatibility suite in `crates/norma-store/tests/storage_compat_v042.rs` now verify lossless read-only/read-write reopen plus explicit rebuild-required errors on tampered magic/version or truncated tails; future format revisions remain to be appended.)* |
| Make evaluation easier to compare | Report correctness separately from timing, record the toolchain and machine for timed runs, and identify tests that need optional data. *(In progress: `norma-eval` JSON scorecards and truth-decay reports now emit separate `correctness`, `timing`, and `environment` groups alongside top-level compatibility fields, and annotate optional lexicon pack dependencies per check.)* |
| Improve multilingual lookup | Add paired queries for ambiguous place names and abbreviations. Compare built-in and optional lexicon results without redistributing restricted inputs. |

If you can reproduce a case that falls outside the [current benchmark](README.md#reproduce-the-results), share a minimal synthetic example using the [contribution guide](CONTRIBUTING.md#report-a-problem).
