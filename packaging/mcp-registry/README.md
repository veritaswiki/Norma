# Official MCP Registry Offline Manifest (`io.github.veritaswiki/norma`)

This directory holds the offline `server.json` manifest for registering **Norma** in the official [Model Context Protocol (MCP) Registry](https://modelcontextprotocol.io/registry) under the reverse-DNS identifier `io.github.veritaswiki/norma`.

> **Status:** Offline preparation only. Do not publish automatically from CI. Publishing requires maintainer review, namespace ownership verification, and a matching release artifact.

## Local Deterministic Verification

Before updating or submitting `server.json`, run the deterministic validator and its unit tests:

```bash
python3 -B scripts/check-mcp-registry.py --repo . --json
python3 -B -m unittest -v scripts/test_mcp_registry.py
```

The checker verifies:

- Required `server.schema.json` (`2025-12-11`) top-level and package fields.
- Exact version alignment between `Cargo.toml` (`[workspace.package].version`), `server.json`'s `version`, and every `packages[].version`.
- `io.github.veritaswiki/norma` namespace format, `stdio` transport declaration, and 64-hex `fileSha256` format.
- Absence of unresolved placeholders, tokens/secrets, or private filesystem paths.

## Pre-Publish Checklist (Manual Maintainer Steps)

1. **Verify namespace ownership (`io.github.veritaswiki/*`):**
   - Install the official `mcp-publisher` CLI from `modelcontextprotocol/registry`.
   - Authenticate with the `veritaswiki` GitHub organization owner account (`mcp-publisher login github`) so the registry can verify ownership of the `io.github.veritaswiki` namespace.
2. **Confirm target distribution package format:**
   - Norma 0.4.3 currently distributes self-contained `.pyz` preview bundles on GitHub Releases (`norma-0.4.3-linux-x86_64.pyz`, plus `norma-0.4.3-darwin-arm64.pyz` built via `.github/workflows/release-preview.yml`, macOS SHA-256 pending macOS release build).
   - Before running `mcp-publisher publish`, confirm the live MCP Registry's accepted package verification method for your release artifact (for example, wrapping the verified release binary in a signed `.mcpb` bundle with matching `fileSha256`, or publishing an `npm`/`pypi`/`oci` wrapper and updating `packages[]` accordingly).
3. **Sync version and digest:**
   - Ensure `Cargo.toml`, GitHub Release tag `v<version>`, `packaging/mcp-registry/server.json`, and `fileSha256` all match the exact released artifact.
   - Re-run `python3 -B scripts/check-mcp-registry.py --repo . --json` and `python3 -B scripts/check-release-parity.py --repo . --json`.
4. **Publish manually (never commit credentials):**
   - Run `mcp-publisher publish packaging/mcp-registry/server.json` from a clean maintainer workstation after interactive authentication.
   - Verify the published entry via the registry API (`GET /v0/servers?search=io.github.veritaswiki/norma`).
