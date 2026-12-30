# Norma source preview

[Build from source](../README.md#try-the-cli) · [Run MCP](mcp.md) · [Release checks](preview-release.md) · [中文进度与验收](development-plan.zh-CN.md)

The workspace builds **Norma 2.0.0** with Blood 0.0.26. The [published preview](linux-preview.md) is **0.4.4**. Keep their binaries, client registrations and stores separate. Use synthetic data in a disposable private directory on a trusted single-user machine.

On the first build, `bash scripts/fetch-blood-deps.sh` fetches and verifies the six dependencies in `package.lock`. Keep Blood's dependency cache outside the checkout. Subsequent checks and builds use `--frozen`. The engine runs locally with no inference service or external vocabulary. See the [verification tiers](../CONTRIBUTING.md#run-the-checks) and [retrieval controls](domain-recall.md).

## Exercise the source build

- Follow the [CLI walkthrough](../README.md#try-the-cli) to replace a claim, inspect a fork and arbitrate the competing tips.
- Use [MCP](mcp.md) to check delta projections, historical reads, bounded blob pages and provenance. Omitting a hint on an inline blob derives one from the checked body.
- [Exchange two stores offline](offline-sync.md) and check that both sides can retrieve the referenced attachments.
- Run the [verification tiers](../CONTRIBUTING.md#run-the-checks) through L3 with `--include-perf` for G01–G25 and the simulated crash sweep. The tests use synthetic data and local processes.

## Test a local Linux candidate

Use Linux x86-64, Bash, Python 3.11+, `jq`, `unzip`, `sha256sum` and the source build tools. Run these commands from the root of the checkout. The packaging script builds a Linux binary and places the same executable, lockfile and notices in both archives.

```bash
bash scripts/package-linux.sh
version=$(./target/release/norma --version | cut -d' ' -f2)
pyz="norma-${version}-linux-x86_64.pyz"
bundle="norma-${version}-linux-x64.mcpb"
(cd target && sha256sum -c "$pyz.sha256" "$bundle.sha256")
python3 -B scripts/check-mcp-registry.py --candidate-bundle "target/$bundle" --json
bash scripts/test-preview.sh "target/$pyz"
(
  set -euo pipefail
  scratch=$(mktemp -d)
  trap 'rm -rf -- "$scratch"' EXIT
  export NORMA_BIN="$scratch/native server"
  unzip -p "target/$bundle" server/norma > "$NORMA_BIN"
  chmod 700 "$NORMA_BIN"
  python3 -B -m unittest -v scripts/test_client_consistency.py
)
```

The installer test uses temporary home, store and Codex configuration directories. It checks the demo, replacement, independent fork, restart, merge, provenance, failed upgrade and uninstall. If Codex is on `PATH`, it also exercises all four tools through the temporary registration and restarts the client.

For a one-time demo run `python3 "target/$pyz"`. To keep a local installation, use `--install`. The installed link is `~/.local/opt/norma-preview-v2/norma`. Only `--codex-add` registers the server and creates a fresh private directory under `~/.local/share/norma-preview-v2-*`. Record the exact path printed. To remove this registration, stop clients and run `codex mcp remove norma-preview-v2`, then `python3 "target/$pyz" --uninstall`. The uninstaller preserves data. The seven-tool 0.4.4 client continues to use `norma-preview`.

Candidate hashes describe a particular local build. Only the separately approved release process updates published hashes. Compare clean builds on matched hosts before distribution.

## Compatibility limits

| Input | Read-only client | Writer | Recovery |
| --- | --- | --- | --- |
| Empty private directory | Opens without creating files | Creates v2 files on demand | Use a separate directory for each trust boundary |
| V2 log, snapshot and blobs | CLI and MCP read with directory mode 0500 and files 0400 | Use 0700 and 0600 | Restart, compact and recheck active tips |
| Torn v2 log tail | Reads valid prefix and reports damage | Recovers the complete prefix before appending | Preserve an offline copy first |
| Empty, truncated or modified v2 snapshot | Fails with `rebuild required` | Fails before replacing the snapshot | Restore a known-good offline copy in a separate directory |
| [Synthetic 0.4.2 and 0.4.4 NMG1 samples](../scripts/fixtures/legacy/README.md) | Rejected without mutation | Rejected before creating v2 files | Open a copy with the matching legacy binary |

V2 stores contain `norma.log`, a chunked zstd `norma.snap`, `norma.blobs` and `norma.lock` as needed. On a format error, stop all clients, preserve the whole directory offline and work from a copy. Do not delete a snapshot or run compaction to force a conversion. For NMG1, use the original version to inspect verified facts and re-enter them in a fresh v2 directory. There is no automatic NMG1 migration. Keep the old store and executable until the new projected values and conflicts are verified. A rollback uses the original store and its original version.

File modes do not encrypt data. See [Security and privacy](../SECURITY.md) before importing anything and [third-party notices](../THIRD_PARTY.md) before redistributing binaries.

[Initial Rust source preview](https://github.com/veritaswiki/Norma/tree/e8264d9c5681d9637ed8cd410b0c7cf56a633bb5) · [Historical results](../README.md#reproduce-the-results)
