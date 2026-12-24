# Security and privacy

Use a dedicated account and an empty data directory on a trusted machine. Keep directories at `0700` and store files at `0600`. File permissions are not encryption. Treat backups, exported context, query output and diagnostic files as sensitive. Redaction is a safeguard and can miss secrets.

Start with synthetic facts. Review documents, histories, imports and any optional model or network configuration before enabling them. Clients with access to the local service may read or change state. Do not expose the HTTP interface to a network or share a store between untrusted clients. Leave optional integrations disabled unless you control both ends.

For a security issue, use GitHub's **Report a vulnerability** option under Security if available. Otherwise request a private contact channel without disclosing the issue publicly. Include the version, platform and a minimal synthetic reproduction in the private report. Do not attach a real store, private prompts, tokens or raw logs.

## Non-Threats

- **Privileged local attackers:** Norma does not defend against an attacker who already holds root or the same OS account privileges on the host.
- **Application-level encryption at rest:** Norma relies on OS filesystem permissions (`0700`/`0600`) and host full-disk encryption rather than implementing in-process store encryption.
- **Public HTTP multi-tenant authentication:** Norma targets single-user local CLI and stdio MCP workflows; remote HTTP/SSE exposure and multi-tenant network authentication are out of scope.

## Security Change Review Triggers

- Changes touching `crates/norma-sys` (`unsafe` FFI/syscall surface), redaction logic (`redact` in `crates/norma-core`), or the MCP stdio transport/schema boundary (`crates/norma-server`) require independent fresh-eyes review at Puck tier **L2** or **L3** (see `AGENTS.md`).
- Specifically, `redact` or MCP boundary changes trigger at least **L2** (`verify-norma.py --tier l2` + independent review), and any `norma-sys` `unsafe` change triggers **L3** (`verify-norma.py --tier l3` + full independent audit).
