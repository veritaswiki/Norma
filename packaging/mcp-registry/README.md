# Native Linux MCP bundle and registry metadata

The Linux build writes two distinct packages. The Python zipapp runs the demo
and installer. The MCP bundle starts the embedded x86-64 executable over stdio
and asks the client for a dedicated private data directory. Both contain the
same binary, dependency list and license notices. See the [v2 source guide](../../docs/source-preview.md)
for build and install tests.

## Rebuild and verify

Use Python 3.11+ for packaging. From the repository root, run

```bash
bash scripts/package-linux.sh
version=$(python3 -B -c 'from pathlib import Path; from scripts.package_preview import read_workspace_version; print(read_workspace_version(Path(".")))')
bundle="norma-${version}-linux-x64.mcpb"
(cd target && sha256sum -c "$bundle.sha256")
python3 -B -m unittest -v scripts/test_mcp_registry.py
python3 -B scripts/check-mcp-registry.py --repo . --candidate-bundle "target/$bundle" --json
```

The candidate check validates both checksums, archive inventories, native
executable bytes and modes, notices, locked dependencies, installer and
target metadata. Keep the published 0.4.4 URL and digest in `server.json`
until a v2 release has been approved. To verify all three published archives
against the current public metadata, use `scripts/check-release-parity.py`
with `--artifacts-dir` as described in the [release checks](../../docs/preview-release.md).

For a new release, update `packaging/mcpb/manifest.json` with the workspace
version before building. Verify the archive and run the server from a temporary
extraction before using its SHA-256 and fixed GitHub release URL in
`server.json`. The zipapp has its own digest. Build tools and host libraries
can affect the bytes, so compare the exact assets selected for distribution.
For a hosted build, put the downloaded MCPB and its matching `.sha256` file
in `dist/`. From the corresponding source revision, run the following check
against the download. It checks the release digest, executable header and mode,
embedded manifest, license notices and lockfile without launching the server.

```bash
python3 -B scripts/check-mcp-registry.py --repo . --bundle "dist/$bundle" --json
```

## Registry submission is separate

`server.json` describes [io.github.veritaswiki/norma](https://registry.modelcontextprotocol.io/v0.1/servers/io.github.veritaswiki%2Fnorma/versions/latest). Local
checks cover the version, URL, digest, stdio transport and common metadata
errors. A GitHub preview does not register the server. Before a separately
authorized registry publication, verify the namespace owner, check the
[registry requirements](https://modelcontextprotocol.io/registry/quickstart),
test installation, restart and removal on a compatible client, and verify
the public GitHub download anonymously. The namespace owner can then use the
official CLI from the repository root. Complete the device login on GitHub
immediately before publishing. The registry session is short-lived. If it
expires, repeat the login and publish commands with the same checked file.

```bash
mcp-publisher validate packaging/mcp-registry/server.json
mcp-publisher login github
mcp-publisher publish --skip-existing packaging/mcp-registry/server.json
curl -fsS "https://registry.modelcontextprotocol.io/v0.1/servers/io.github.veritaswiki%2Fnorma/versions/$version"
```

Confirm that the version is active and the package URL, SHA-256 and stdio
transport match the manifest. Check the latest listing as well. Keep
credentials out of the repository and do not publish from CI.
