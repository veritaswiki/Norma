# Linux preview release gates · 发布前检查

Maintainer checklist. [0.4.3](https://github.com/veritaswiki/Norma/releases/tag/v0.4.3) Linux x86-64 preview bundle is prepared locally, and macOS Apple Silicon (`norma-0.4.3-darwin-arm64.pyz`) is attached with SHA-256 `9abc056d5720195f030e9be166a6872fa4663bc887e4e86c38015610285d2cf7`. See [installation instructions](linux-preview.md). 0.4.3 Linux x86-64 预览包已完成本地构建准备，macOS Apple Silicon（`norma-0.4.3-darwin-arm64.pyz`）已上传至 Release，SHA-256 为 `9abc056d5720195f030e9be166a6872fa4663bc887e4e86c38015610285d2cf7`。以下为维护者验收清单。

1. Confirm the public source revision and version. Rebuild in two clean directories, compare digests and inspect notices. Check the executable's glibc symbols, architecture and dynamic dependencies. Run the preview tests with Codex in PATH. Test offline as a non-root user without Cargo or a C compiler and with `/proc` mounted. Confirm a broken upgrade preserves the old executable and uninstall preserves real test data.
2. With separate approval, attach the exact `.pyz`, its `.sha256` and the recording to the fixed GitHub Release. Publish the digest separately. Verify anonymously from a fresh machine **before** offering this command to users. If any bytes change, regenerate the digest and repeat verification. Never reuse a released tag for changed bytes.

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.3-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.3/$f" -o "$f"; echo "c1a8754827f741b04541b51ccc8d782b999380b411dcfad1bc60936b8c337885  $f" | sha256sum -c -; python3 "$f")
```

先确认版本、复构摘要、运行库和许可，再用无编译器环境验证失败回退与保留数据。获得发布授权后上传固定版本和实拍，独立公布摘要，匿名验收通过才将上面命令移至用户入口。不要覆盖已发版本。

## Registry requires a separate package · 目录需另行打包

`io.github.veritaswiki/norma` is a candidate only. GitHub lists `veritaswiki` as a user. The maintainer must authenticate as the namespace owner; a missing listing does not reserve the name. The [Registry](https://modelcontextprotocol.io/registry/quickstart) hosts metadata. Neither this Python zipapp nor a plain tarball is a supported server package.

Prefer a [native MCPB](https://modelcontextprotocol.io/registry/package-types#mcpb-packages) for a compatible Linux client. Include licenses, a manifest declaring Linux x64, the binary and stdio arguments `--data-dir`, a private absolute store path chosen for this client, and `mcp`. Verify install, restart and removal on the target client before releasing the `.mcpb` on GitHub. Use `registryType: mcpb`, the fixed release URL as `identifier`, the **MCPB's own** `fileSha256` and stdio transport. Run `mcp-publisher validate` on `server.json` before seeking publication approval. No directory submission is required for Codex stdio.

候选名不代表已取得命名权。由 GitHub 账号持有人验证归属；当前包不能直接上架。优先评估 Linux 原生 MCPB，实测支持该格式的目标客户端后再公开托管，以该包自身的摘要填写元数据并本地校验。注册目录与 Codex 本地接入互不依赖。
