# Linux and macOS preview release checks · 发布前检查

[Preview 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4) · [Installation and recovery](linux-preview.md) · [Native MCP bundle](../packaging/mcp-registry/README.md)

## Candidate and published versions · 候选版与已发布版

The current source builds 2.0.0. The installation commands and literal digests on this page refer to published 0.4.4 downloads. Keep the website, registry URL and published digests unchanged while validating the [local candidate](source-preview.md#test-a-local-linux-candidate). Before distribution, complete the [independent review](../SECURITY.md) and document the source revision, build environment and signing status.

1. Confirm the public source revision, all five package versions, the workspace toolchain and the dependency lock. Run [L3 and the independent audit](../SECURITY.md#security-change-review-triggers). Rebuild in two clean directories, compare digests and inspect notices. Check the executable's glibc symbols, architecture and dynamic dependencies. Run the preview tests with Codex in PATH. Test offline as a non-root user without Blood or a C compiler and with `/proc` mounted. Confirm a broken upgrade preserves the old executable and uninstall preserves real test data.
2. With separate approval, attach the exact `.pyz`, its `.sha256` and the recording to the fixed GitHub Release. Publish the digest separately. Verify anonymously from a fresh machine **before** offering this command to users. If any bytes change, regenerate the digest and repeat verification. Never reuse a released tag for changed bytes.

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

先确认版本、复构摘要、运行库和许可，再用无编译器环境验证失败回退与保留数据。获得发布授权后上传固定版本和实拍，独立公布摘要，匿名验收通过才将上面命令移至用户入口。不要覆盖已发版本。

## Native MCP bundle · 原生 MCP 包

Build the Linux zipapp and MCPB together with `bash scripts/package-linux.sh`.
Check that `server/norma` is executable and byte-identical to the zipapp's
`norma`. Inspect the notices, validate the manifest, then test tool discovery,
writes and reads across a restart using a private temporary directory.
Run the [registry checks](../packaging/mcp-registry/README.md) with
`--candidate-bundle` on the selected MCPB and its sibling zipapp. Test the
extracted server with `scripts/test_client_consistency.py`. Use `--bundle`
only when the registry metadata points to the exact candidate version and digest. Upload each archive with its own SHA-256 file.

Linux 两种包应包含同一份可执行文件和许可声明。用临时库验证工具发现、写入和重启读取，
再逐包核对摘要。GitHub 发布与 MCP 目录上架分开处理。

## Apple Silicon · 苹果芯片

`norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`

Dispatch the preview workflow for the candidate revision. Require the native
macOS build, checksum and smoke test to pass before attaching the zipapp
and its checksum. The default Apple Silicon runner is `macos-26`. Choose
`macos-15` for another native installation test or if the default image is
unavailable. Compare clean builds on the same image and toolchain. SDKs can
change the bytes. Record which image produced the selected archive and put
its digest in both READMEs and the site. If neither image is available, leave
that platform pending and preserve prior assets.

Native v2 builds use the pinned Blood toolchain. The packager copies the
executable to a temporary staging directory, removes any linker signature,
derives a content UUID, then ad hoc signs and verifies the staged copy with
`codesign`. The packager leaves prebuilt
inputs supplied via `--binary` alone. Test the final signed archive on the
selected runner. A valid ad hoc signature provides no publisher identity.

macOS 包须由原生构建任务完成自测。默认使用 macOS 26，资源不足时可选 macOS 15。
在同一系统镜像和工具链上对比两次构建，核验后按最终文件同步双语说明和网站。

## Stage files for review · 暂存待审核文件

Use **Preview Release Artifacts (Manual)** on the release branch. The default
run builds both platforms and keeps the results as Actions artifacts. Choose
one platform to test or retry it separately. The optional `stage_draft` input
requires the repository owner, `run_smoke_test`, and an existing draft whose
version and target match the selected revision. It verifies a clean rebuild
before uploading. It never overwrites existing assets or publishes a release.

For an approved release, download the staged files and verify the hashes of the
two zipapps and Linux MCPB. Use those exact digests in both READMEs, the site,
release guides and `server.json`. Keep all three archives and their three
checksum files in `dist/`. Validate this set against the updated metadata.

```bash
python3 -B scripts/check-release-parity.py --artifacts-dir dist --require-workspace-match --json
python3 -B scripts/check-mcp-registry.py --bundle dist/*.mcpb --require-workspace-match --json
```

For the existing 0.4.4 release, run `check-release-parity.py --artifacts-dir dist`
without the workspace equality flag. The v2-only manifest checker cannot
validate a seven-tool bundle against the current native source manifest.
To check the seven-tool bundle against its matching source, put the verified
0.4.4 files in `dist/` and run the release branch checker from a temporary
directory. The commit below contains the published digest.

```bash
(
  set -euo pipefail
  src=$(mktemp -d)
  trap 'rm -rf -- "$src"' EXIT
  git archive 360ecda4db947064e4f2d1064e883dd1a6964e11 | tar -xf - -C "$src"
  python3 -B scripts/check-release-parity.py --artifacts-dir dist --json
  python3 -B "$src/scripts/check-mcp-registry.py" --repo "$src" --bundle dist/norma-0.4.4-linux-x64.mcpb --json
)
```

Different compilers, linkers or system libraries may yield different binaries.
If only documentation and checksums change, confirm that build inputs still
match the tested revision. If packaging or code changes, rebuild before tagging.

默认任务只生成构建产物。仓库所有者可显式开启暂存，把通过自测和重复构建比对的
文件上传到同一分支的发布草稿。重新下载核对后，再更新各入口的摘要并发布。
