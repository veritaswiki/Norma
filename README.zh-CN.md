# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![许可证](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [English](README.md)

**Norma 是给 AI 智能体用的本地记忆引擎，能区分事实更新和证据冲突。** 它用 Rust 实现，把事实、规则和证据整理成不超出指定 token 预算的上下文。默认读取路径无需调用模型、向量嵌入服务或使用 API 密钥。

API 端口从 `8080` 改成了 `9090`，随后另一个工具又报出 `7070`。智能体该连哪个端口？

- 如果你写入 `9090` 时明确指定要替换的旧记录，下次查询只会看到 `svc:api.port = "9090"`，不会再读到 `8080`。
- 如果另一个工具直接写入 `7070`，没有说明它读过哪个版本，Norma 会标记 `!CONFLICT` 和 `PROBE_REQUIRED`。智能体应先核实服务状态，再决定连接哪个端口。

[命令行示例](#命令行示例) · [接入 MCP](#接入-mcp) · [架构](#架构) · [复现实测结果](#复现实测结果) · [路线图](ROADMAP.md)

**[源码预览版](docs/source-preview.md)**：请在可信的单用户 Linux 机器上，用临时目录和模拟数据试用。存储格式与接口可能变化。导入数据前，请阅读[安全与隐私说明](SECURITY.md)。

**[Linux x86-64 预览版 0.4.2](https://github.com/veritaswiki/Norma/releases/tag/v0.4.2)** · [官网交互演示与实拍](https://norma.wiki/?lang=zh) · [安装、接入 Codex 或卸载](docs/linux-preview.md) · [MCP 客户端实测](docs/clients.md)

在 Bash 中运行，需要 Python 3.9+、glibc 2.39+、libgcc_s、curl 和 sha256sum。命令会下载并校验固定版本，在临时库试跑端口示例后清理。无需 root 或编译器，不改客户端配置。已实测 Debian 13。

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.2-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.2/$f" -o "$f"; echo "94abbc00ccd81f418d01781a56b980bcc0e49561cbe22973bc3a5ed2934b9961  $f" | sha256sum -c -; python3 "$f")
```

## 命令行示例

准备 Git、稳定版 Rust 和 Cargo（支持 2024 版）、C 工具链、Bash 与 `jq`。Cargo 需要从软件源或本地缓存获取锁定版本的依赖。请在同一个终端中依次运行以下代码。

```bash
git clone https://github.com/veritaswiki/Norma.git
cd Norma
CARGO_BUILD_JOBS=4 cargo build --release --locked -p norma-cli
```

保存第一次观测的记录 ID，再用它指定要替换的旧值。示例中的 `demo:` 模拟工具提供的证据引用，Norma 不会主动探测你的网络。

```bash
DATA_DIR=$(mktemp -d)
norma() { ./target/release/norma --data-dir "$DATA_DIR" "$@"; }
port() {
  norma assert --space default --kind state --subject svc:api \
    --slot port --value "$1" --witness tool_receipt \
    --evidence-ref "demo:$1" --json "${@:2}"
}
context() {
  norma compile --space default --query 'svc:api port' \
    --max-tokens 256 --format json | jq -r .full_text
}
old=$(port 8080 | jq -er .atom.atom_id)
port 9090 --supersedes-id "$old" | jq .superseded_ids
context
```

替换结果会列出旧记录 ID，编译后的上下文应包含 `svc:api.port = "9090"`。再模拟一个没读过这次更新的工具：

```bash
port 7070 | jq .contested_conflict_group
context
```

这次冲突组 ID 不为空，命令行会输出类似下面的标记（省略了记录 ID、值和序号）：

```text
[!CONFLICT slot=svc:api.port] … => PROBE_REQUIRED
```

用 `norma recall 'svc:api port' --space default --limit 5 --json` 查看检索结果，用 `norma doctor --json` 检查存储状态。试用完毕后，只清理本次创建的临时目录。

## 接入 MCP

在支持 Model Context Protocol 的客户端中，选择标准输入输出（stdio）。命令填写 `target/release/norma` 的绝对路径，依次传入三个参数：`--data-dir`、独立数据目录的绝对路径、`mcp`。无需开放 HTTP 端口。

[可直接运行的 Python 示例](docs/mcp.md) 会启动独立进程，依次调用 `mem_assert` 和 `mem_compile`，检查新端口是否替换了旧端口。读写请使用相同的 `space_id`。调用方需要自行核实证据是否可信。

## 架构

![CLI 或 MCP 将读写请求发给 norma-store。它通过 norma-engine 读写本地数据，筛选证据后交给 norma-core 编译，最后将 NORM/1 上下文返回给调用方。](docs/architecture.svg)

[存储层](crates/norma-store/src/recall/compile.rs)按作用域检索证据，[引擎](crates/norma-engine/src)使用本地 NMG1 文件和预写日志保存状态。[编译器](crates/norma-core/src/compiler)将固定前缀、大对象引用和本次查询所需的事实组织为 `NORM/1` 上下文。评测程序独立运行。

## 复现实测结果

在仓库根目录执行[合成基准测试](crates/norma-eval/src/truth_decay_bench.rs)。`norma-eval` 只用 release 模式运行。

```bash
CARGO_BUILD_JOBS=4 cargo run --release --locked -p norma-eval -- \
  --truth-decay-bench --json
```

| 合成场景 | [源码预览版](https://github.com/veritaswiki/Norma/commit/e8264d9c5681d9637ed8cd410b0c7cf56a633bb5)实测 |
| --- | --- |
| 对同一字段连续写入 500 次 | 499 条旧记录被替换，最终只召回最新值 |
| 20 个字段，每个字段有两次相互竞争的写入 | 捕获 20 组冲突，编译结果标记了全部 20 组 |
| 25 次尝试用同一证据给自身作证 | 25 次均被拒绝 |
| 20 个文件，其中 10 个发生变化 | 检出 10 个变化，无误报或漏报 |

这些指标只反映固定输入下的状态变化与检索行为，不能推断智能体回答准确率、生产延迟或实际使用规模。更多检查见 [CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) 和[本地验证步骤](CONTRIBUTING.md#run-the-checks)。

## 参与贡献与许可

欢迎按[贡献指南](CONTRIBUTING.md)提交最小复现用例。[路线图](ROADMAP.md)列出后续验证方向，[预览版说明](docs/source-preview.md)列出兼容性限制。

Norma 源码采用 [Apache-2.0](LICENSE) 许可。依赖项、内置数据和可选数据源的授权见[第三方声明](THIRD_PARTY.md)。
