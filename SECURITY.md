# Security and privacy

Use a dedicated account and an empty data directory on a trusted machine. Keep directories at `0700` and store files (`norma.log`, `norma.snap`, `norma.blobs`, `norma.lock`) at `0600`. File permissions are not encryption. Treat backups, exported context, query output, and diagnostic files as sensitive. Redaction is a safeguard and can miss secrets.

Start with synthetic facts. Review documents, histories, and imports before loading them. Local processes with access to the store directory may read or mutate state. Norma exposes no network listener and enforces `caps` without `.Net` or `.Db` at compile time; never share a store across untrusted accounts or clients.

For a security issue, use GitHub's **Report a vulnerability** option under Security if available. Otherwise request a private contact channel without disclosing the issue publicly. Include the version, platform, and a minimal synthetic reproduction in the private report. Do not attach a real store, private prompts, tokens, or raw logs.

## Non-Threats

- **Privileged local attackers:** Norma does not defend against an attacker who already holds root or the same OS account privileges on the host.
- **Application-level encryption at rest:** Norma relies on OS filesystem permissions (`0700`/`0600`) and host full-disk encryption rather than implementing in-process store encryption.
- **Public HTTP multi-tenant authentication:** Norma targets single-user local CLI and stdio MCP workflows; remote HTTP/SSE exposure and multi-tenant network authentication are out of scope.

## Security Change Review Triggers

- Norma v2 is pure Blood (`0.0.26`) with **zero `unsafe`**, **zero FFI (`allow_ffi`/`@ptr`/`extern service`)**, and compiler-enforced package capabilities (`norma_core` `caps: []`, `norma_store` `[.Fs, .Clock]`, `norma_mcp` `[.Fs, .Clock, .Stdio]`, `norma_cli` `[.Fs, .Clock, .Env, .Stdio]`).
- Changes touching redaction (`packages/norma_core/redact.blood`, including `Redactor.redact_claim_payload` split-secret enforcement), filesystem/TOCTOU/permission guards (`packages/norma_store/fs_guard.blood`), blob/log/import/sync persistence (`packages/norma_store/{log_snap,store,write,query,sync_admin}.blood`), or the MCP stdio/firewall/schema boundary (`packages/norma_mcp/{stdio,firewall,schema,v2_server}.blood`) require independent fresh-eyes review at tier **L2** or **L3** (see [verification tiers](CONTRIBUTING.md#run-the-checks)).
- Specifically, redaction, `ReadOnlyFs`, or MCP boundary changes trigger at least **L2** (`verify-norma.py --tier l2` + independent review), and any capability-manifest, persistence/crash-safety, or `G06`/`G10`/`G16`/`G21`/`G22`/`G25` change triggers **L3** (`verify-norma.py --tier l3 --include-perf` + full independent audit).
