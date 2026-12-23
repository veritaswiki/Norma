# Norma source preview

This preview lets you build Norma from source, try the [CLI](../README.md#try-the-cli) or [MCP server](mcp.md), and run synthetic evaluations on a trusted Linux machine. Start with a new, disposable store. Do not use production data.

Current workspace baseline: `0.4.2` ([Linux x86-64 Preview 0.4.2](https://github.com/veritaswiki/Norma/releases/tag/v0.4.2) · [Linux preview guide](linux-preview.md) · [Local verification](../CONTRIBUTING.md#run-the-checks)).

Historical initial source-preview snapshot: [commit `e8264d9c`](https://github.com/veritaswiki/Norma/tree/e8264d9c5681d9637ed8cd410b0c7cf56a633bb5) · [CI for that snapshot](https://github.com/veritaswiki/Norma/actions/runs/50700335586) · [Benchmark results](../README.md#reproduce-the-results)

## What you can try

- Replace a known fact by ID, then submit a conflicting observation and inspect the compiled context.
- Keep a query within a token budget and retrieve larger items separately by handle.
- Run the [evaluation suite](../CONTRIBUTING.md#run-the-checks) independently of the agent. The default read path and synthetic benchmark do not require a model service.

The source includes a Cargo lockfile, built-in lookup tables and a separate evaluation harness. It ships without prebuilt binaries, benchmark datasets, a generated NLX1 lexicon or deployment automation. The workspace disables publication to the Cargo registry. Package versions do not promise a stable wire or storage format.

## Compatibility limits

The on-disk format, CLI and MCP interfaces may change. Do not open your only copy of an existing store with this preview. Keep any backups private. File permissions do not encrypt data, and redaction can miss secrets. See [Security and privacy](../SECURITY.md).

The built-in tables use [versioned public data and project search rules](../THIRD_PARTY.md#sources-of-the-built-in-tables). For example, `Georgia` names the country; use `Georgia state` for the US state. `Suzhou` resolves to China without choosing a province, while `苏州` and `宿州` resolve to different provinces. The fallback does not resolve every ambiguity.

The optional lexicon recognizes `cmd` as `command` and `猫` as `cat`, but does not expand `repo` to `repository`. Topic links such as allergy and asthma indicate related terms, not subtypes. Pin the same NLX1 file for indexing and retrieval. Evaluate a rebuilt pack on a separate store before switching.

The [Apache-2.0 license](../LICENSE) covers Norma's source. Check the [third-party notices](../THIRD_PARTY.md) before redistributing any data or binaries.
