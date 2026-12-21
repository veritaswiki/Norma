# Norma roadmap

The [source preview](docs/source-preview.md) already lets agents replace facts, flag conflicts and compile local context. The next questions concern how reliably those behaviors hold across clients, restarts and different inputs. These are proposed priorities, with no scheduled release dates.

| Priority | What would count as progress |
| --- | --- |
| Make client updates easier to verify | Publish matching CLI and MCP examples for a stale read, a process restart and a confirmed replacement. Check the conflict group and final active value in each case. |
| Document storage compatibility | Test a disposable snapshot against each proposed format change. Record which versions can reopen it and when a rebuild is required. |
| Make evaluation easier to compare | Report correctness separately from timing, record the toolchain and machine for timed runs, and identify tests that need optional data. |
| Improve multilingual lookup | Add paired queries for ambiguous place names and abbreviations. Compare built-in and optional lexicon results without redistributing restricted inputs. |

If you can reproduce a case that falls outside the [current benchmark](README.md#reproduce-the-results), share a minimal synthetic example using the [contribution guide](CONTRIBUTING.md#report-a-problem).
