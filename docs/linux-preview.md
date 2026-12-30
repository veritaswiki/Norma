# Linux x86-64 and Apple Silicon · 免编译试用

[Linux](#linux) · [macOS](#macos) · [MCPB](#native-mcp-bundle--原生-mcp-包)

This page covers the published seven-tool 0.4.4 preview. For the four-tool source build, see the [v2 candidate guide](source-preview.md#test-a-local-linux-candidate).

本页适用于已发布的七工具 0.4.4 预览版。四工具源码版的构建、隔离安装和兼容性见 [v2 候选包指南](source-preview.md)。

## Linux

Download the `.pyz` and `.sha256` from [Linux Preview 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4) into one directory. The `.pyz` is a ZIP containing the native executable and a standard-library Python launcher. Requires Python 3.9+, glibc 2.39+, libgcc_s, `sha256sum`, `/proc` and an executable temporary directory. Checked on Debian 13 and GitHub's hosted Ubuntu runner. No Rust, root, model or account needed for the demo.

从 [Linux 预览版 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4) 下载 `.pyz` 和 `.sha256` 到同一目录。`.pyz` 是包含原生程序与 Python 标准库启动器的 ZIP。需要 Python 3.9+、glibc 2.39+、libgcc_s、`sha256sum`、`/proc` 和允许执行程序的临时目录。已在 Debian 13 与 GitHub 托管的 Ubuntu 构建机上试跑。演示无需 Rust、root、模型或账号。

```bash
sha256sum -c norma-0.4.4-linux-x86_64.pyz.sha256 && python3 norma-0.4.4-linux-x86_64.pyz
```

Add `--step` to pause between writes. Check the record ID, then `9090` without `8080`. The independent `7070` triggers `!CONFLICT`. MCP hides the values (`ARBITRATION_REQUIRED`); after the writer closes, the CLI shows `PROBE_REQUIRED`. The demo restarts MCP on the same temporary store, checks the conflict and removes the store on normal exit. It never probes a real port.

加 `--step` 可逐步查看记录 ID 和替换结果。独立写入 `7070` 后，MCP 隐藏冲突值并提示 `ARBITRATION_REQUIRED`。关闭写入进程后，CLI 展示两个候选值和 `PROBE_REQUIRED`。演示在同一临时库重启 MCP 验证冲突，正常退出后清理。不会探测真实端口。

## macOS

On Apple Silicon, use native arm64 Python 3.9+ and macOS 13 or later.
Download the Darwin archive and its checksum from the same release. Check
the digest against the [README](../README.md) before running the demo.
The native build and installer tests run on GitHub's macOS 26 runner.
The executable has an ad hoc signature. This preview has no Developer ID
signature or Apple notarization. Keep Gatekeeper enabled.

苹果芯片 Mac 请使用 macOS 13 或更高版本和原生 arm64 的 Python 3.9+。从同一发布页下载
Darwin 安装包和对应的校验文件。先对照[中文说明](../README.zh-CN.md)中的摘要。
构建与安装自测使用 GitHub 的 macOS 26 主机。程序使用临时签名，未经
Developer ID 签名和 Apple 公证。请保留 Gatekeeper 安全设置。

```bash
shasum -a 256 -c norma-0.4.4-darwin-arm64.pyz.sha256 && python3 norma-0.4.4-darwin-arm64.pyz
```

The actions below use Linux filenames. On macOS, use
`norma-0.4.4-darwin-arm64.pyz` for the same `--install`, `--codex-add` and
`--uninstall` options. A security warning or failed checksum is a reason to
stop and check the source. Avoid disabling platform protections.

下方示例使用 Linux 文件名。在 macOS 上使用 `norma-0.4.4-darwin-arm64.pyz`，
安装、注册或卸载的选项相同。若系统拦截运行或校验失败，请停止并核实来源，保留系统安全设置。

## Install, then opt into Codex · 安装与授权注册分开

Upgrading from 0.4.3 or earlier? Stop all clients, back up your store offline, verify the new files and run `--install` again. Restart clients after the switch. Do not repeat `--codex-add` for an existing entry. See [tested clients](clients.md).

从 0.4.3 或更早版本升级时，先退出所有客户端，离线备份数据目录，校验新包后再次执行 `--install`，再重启客户端。已有注册无需重跑 `--codex-add`。见[客户端实测](clients.md)。

After verification, run only the actions you want. Installation tests a fresh store before switching the link at `~/.local/opt/norma-preview/norma`. It changes neither PATH nor client settings. Keep the archive for notices and removal.

校验后按需执行。安装先在新临时库自测，再切换 `~/.local/opt/norma-preview/norma` 链接，不改 PATH 或客户端设置。保留原包以便查阅许可和卸载。

```bash
python3 norma-0.4.4-linux-x86_64.pyz --install
```

Only `--codex-add` changes your current Codex profile. It refuses a duplicate `norma-preview`, creates a fresh private store under `~/.local/share/norma-preview-*` and prints its path. This enables local read/write tools across sessions in that profile. Use synthetic data and a separate profile per trust boundary. Restart Codex and inspect `/mcp`. For other clients use [stdio JSON](mcp.md#configure-a-client) with the installed absolute path.

只有 `--codex-add` 会修改当前 Codex 配置。若 `norma-preview` 已存在则停止，否则会在 `~/.local/share/norma-preview-*` 新建私有库并打印路径。同一配置的会话可通过工具读写该库，请用模拟数据，不同信任范围分开配置。重启 Codex 后查看 `/mcp`。其他客户端参照 [stdio JSON](mcp.md#configure-a-client)，替换为安装后的绝对路径。

```bash
python3 norma-0.4.4-linux-x86_64.pyz --codex-add
codex mcp get norma-preview
```

## Remove or recover · 卸载与失败处理

Stop clients first. Remove only a registration you created. Uninstall leaves client settings, stores and unrelated files intact. Re-registering creates a different store. Save the original path if you need it.

先停止客户端。仅当上一步由你注册成功时才运行第一行。第二行仅移除预览链接与内容匹配的程序，保留数据、配置和其他文件。重新注册会新建库，请记下原路径。

```bash
codex mcp remove norma-preview
python3 norma-0.4.4-linux-x86_64.pyz --uninstall
```

Stop on checksum failure. Compare with a separately trusted digest: a sidecar alone cannot authenticate the publisher. For `Permission denied` use a private executable `TMPDIR`; for missing runtime libraries use the source build on a compatible host. On a failed upgrade the previous link stays active. To revert after a successful switch, reinstall the previous verified package. Never open a newer store with older software: use a fresh profile or an offline backup. A failed Codex add may leave an empty store; check `codex mcp get` before retrying.

校验失败不要运行。用独立可信渠道核对摘要，同源校验文件不能验证发布者。权限错误时指定允许执行的私有 `TMPDIR`；运行库不兼容则在合适环境从源码构建。升级自测失败不会切换旧链接。成功后如需回退，重装原已验证包；不要用旧程序打开新版库，请换新配置或离线备份。Codex 注册失败可能留下空库，先用 `codex mcp get` 确认状态再重试。

## Native MCP bundle · 原生 MCP 包

For a Linux x86-64 client with native MCP bundle support, download
`norma-0.4.4-linux-x64.mcpb` and its own `.sha256` from the same release.
Verify it with `sha256sum -c norma-0.4.4-linux-x64.mcpb.sha256` before
installing through the client. Choose a dedicated private directory.
For Codex follow the zipapp instructions above.

支持原生 MCP 包的 Linux x86-64 客户端可以使用同一版本的
`norma-0.4.4-linux-x64.mcpb`。下载配套的校验文件，用上方命令核对摘要后，
通过客户端安装并选择独立私有目录。Codex 用户请使用前面的安装步骤。

## Build and audit · 构建与核验

The published `0.4.4` archives above were built on GitHub's hosted Ubuntu x86-64 and macOS 26 runners prior to the Norma v2 (`2.0.0`, Blood `0.0.26`) migration. On the current source branch, `scripts/package-linux.sh` and `scripts/package-macos.sh` dynamically read the package version and pinned toolchain from `packages/norma_cli/package.blood` and `workspace.blood`, verify `package.lock` with `--frozen`, and fix ZIP order and timestamps while bundling `LICENSE`, `NOTICE`, `THIRD_PARTY.md`, `licenses/`, `package.lock`, and `dependencies.txt`. System `libc` is dynamically linked, not bundled. Compare clean builds on the same host image and review notices again before redistribution.

上方已发布的 `0.4.4` 预览包由 GitHub 托管的 Ubuntu 与 macOS 26 构建机在 Norma v2（纯 Blood `0.0.26`）迁移前生成。当前源码分支上的 `scripts/package-linux.sh` 与 `scripts/package-macos.sh` 动态读取 `packages/norma_cli/package.blood` 版本与 `workspace.blood` 工具链，按 `package.lock`（`--frozen`）构建，固定 ZIP 顺序和时间戳，并打包 `LICENSE`、`NOTICE`、`THIRD_PARTY.md`、`licenses/`、`package.lock` 与 `dependencies.txt`；系统 `libc` 动态链接不随包分发。公开发布前请在相同系统镜像上重复构建并核对实际内容。

To rebuild 0.4.4 use its [tagged source](https://github.com/veritaswiki/Norma/tree/v0.4.4). To check an existing verified download from this checkout, put it in `target/` and run the commands below. The current packaging script builds v2.

复构旧版请使用 0.4.4 标签对应的源码。使用当前仓库验收已下载的旧版时，先核对摘要，再把文件放入 `target/`。

```bash
bash scripts/test-preview.sh target/norma-0.4.4-linux-x86_64.pyz
python3 -m zipfile -l target/norma-0.4.4-linux-x86_64.pyz
```
