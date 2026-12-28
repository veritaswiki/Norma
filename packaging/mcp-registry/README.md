# Native Linux MCP bundle and registry metadata

The Linux build writes two distinct packages. The Python zipapp runs the demo
and installer. The MCP bundle starts the embedded x86-64 executable over stdio
and asks the client for a dedicated private data directory. Both contain the
same binary, dependency list and license notices. See the [preview guide](../../docs/linux-preview.md)
for platform requirements.

## Rebuild and verify

Use Python 3.11+ for packaging. From the repository root, run

```bash
bash scripts/package-linux.sh
version=$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["workspace"]["package"]["version"])')
bundle="norma-${version}-linux-x64.mcpb"
(cd target && sha256sum -c "$bundle.sha256")
python3 -B -m unittest -v scripts/test_mcp_registry.py
python3 -B scripts/check-mcp-registry.py --repo . --bundle "target/$bundle" --json
```

For a new release, update `packaging/mcpb/manifest.json` with the workspace
version before building. Verify the archive and run the server from a temporary
extraction before using its SHA-256 and fixed GitHub release URL in
`server.json`. The zipapp has its own digest. Build tools and host libraries
can affect the bytes, so compare the exact assets selected for distribution.
For a hosted build, put the downloaded MCPB and its matching `.sha256` file
in the same directory. Pass the downloaded path to `--bundle` from the tagged
source tree. The check inspects the executable header and mode, embedded
manifest, license notices and lockfile without launching the server.

## Registry submission is separate

`server.json` is offline metadata for `io.github.veritaswiki/norma`. Local
checks cover the version, URL, digest, stdio transport and common metadata
errors. A GitHub preview does not register the server. Before a separately
authorized registry publication, verify the namespace owner, check the
[registry requirements](https://modelcontextprotocol.io/registry/quickstart),
run `mcp-publisher validate packaging/mcp-registry/server.json` and test
install, restart and removal on a compatible client. The namespace owner
publishes through the official CLI and verifies the listing. Keep credentials
out of the repository and do not publish from CI.
