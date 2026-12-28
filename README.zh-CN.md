# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![许可证](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [English](README.md)

**Norma 是给 AI 智能体用的本地记忆引擎，能区分事实更新和证据冲突。** 它用 Rust 实现，把事实、规则和证据整理成不超出指定 token 预算的上下文。默认读取路径无需调用模型、向量嵌入服务或使用 API 密钥。

API 端口从 `8080` 改成了 `9090`，随后另一个工具又报出 `7070`。智能体该连哪个端口？

- 如果你写入 `9090` 时明确指定要替换的旧记录，下次查询只会看到 `svc:api.port = "9090"`，不会再读到 `8080`。
- 如果另一个工具直接写入 `7070`，没有说明它读过哪个版本，Norma 会标记 `!CONFLICT` 和 `PROBE_REQUIRED`。智能体应先核实服务状态，再决定连接哪个端口。

[命令行示例](#命令行示例) · [接入 MCP](#接入-mcp) · [架构](#架构) · [复现实测结果](#复现实测结果) · [开发计划](docs/development-plan.zh-CN.md)

**[源码预览版](docs/source-preview.md)**：请在可信的单用户 Linux 机器上，用临时目录和模拟数据试用。存储格式与接口可能变化。导入数据前，请阅读[安全与隐私说明](SECURITY.md)。

**[Linux x86-64 预览版 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)** · [官网交互演示与实拍](https://norma.wiki/?lang=zh) · [安装、接入 Codex 或卸载](docs/linux-preview.md) · [MCP 客户端实测](docs/clients.md)

在 Bash 中运行，需要 Python 3.9+、glibc 2.39+、libgcc_s、curl 和 sha256sum。命令会下载并校验固定版本，在临时库试跑端口示例后清理。无需 root 或编译器，不改客户端配置。已实测 Debian 13。

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

**[macOS 苹果芯片版](docs/linux-preview.md#macos)** · `norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`。从同一发布页下载安装包与校验文件。在 macOS 13 或更高版本上使用原生 arm64 的 Python 3.9+。

**[Linux 原生 MCP 包](docs/linux-preview.md#native-mcp-bundle--原生-mcp-包)** · 支持原生扩展包的客户端可安装 `.mcpb`。Codex 用户按上方的安装说明操作。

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

[用工作区文件校验事实](docs/file-anchors.md)，在文件变化后排除过期证据。

## 接入 MCP

在支持 Model Context Protocol 的客户端中，选择标准输入输出（stdio）。命令填写 `target/release/norma` 的绝对路径，依次传入三个参数：`--data-dir`、独立数据目录的绝对路径、`mcp`。无需开放 HTTP 端口。

[可直接运行的 Python 示例](docs/mcp.md) 会启动独立进程，依次调用 `mem_assert` 和 `mem_compile`，检查新端口是否替换了旧端口。读写请使用相同的 `space_id`。调用方需要自行核实证据是否可信。

## 架构

![CLI 或 MCP 将读写请求发给 norma-store。它通过 norma-engine 读写本地数据，筛选证据后交给 norma-core 编译，最后将 NORM/1 上下文返回给调用方。](docs/architecture.svg)

[存储层](crates/norma-store/src/recall/compile.rs)按作用域检索证据，[引擎](crates/norma-engine/src)使用本地 NMG1 文件和预写日志保存状态。[编译器](crates/norma-core/src/compiler)将固定前缀、大对象引用和本次查询所需的事实组织为 `NORM/1` 上下文。评测程序独立运行。

## 复现实测结果

### v0.4.3 严公平评测（Norma v0.4.3 对比 BM25）

**Phase 1 — 零 LLM 检索赛道（共 1,529 题，不调用 LLM，无向量嵌入服务）：**

| 基准集 | 题数 | 指标 | Norma v0.4.3 | BM25 | 差值 | 关键分片与说明 |
| --- | ---: | --- | ---: | ---: | ---: | --- |
| `PrecisionMemBench` | 77 | 准确率 | **92.21%** | 10.39% | **+81.82 pp** | 确定性状态替换与冲突追踪 |
| `recall-eval`（6 分片） | 676 | micro `found@8` | **61.98%**（419/676） | 44.97% | **+17.01 pp** | `sharegpt-en` 100.0%、`sharegpt-zh` 98.0%、`swe-chat-pt` 72.22%、`pi-sessions` 47.00%（p50 248ms）、`funes-memory` 46.67%（p50 52.6ms） |
| `LegalBench-RAG` | 776 | `recall@5` | **32.93%** | 17.15% | **+15.78 pp** | `unplaced_chars = 0` |

**Phase 2 — 严公平智能体问答赛道（DeepSeek V4.1 Flash，`raw_response=None`，检索上下文 `<= 4,400` tok）：**

| 基准集 | 题数 | 题型 | Norma v0.4.3 | BM25 | 差值 | 上下文开销、分项与已知弱项 |
| --- | ---: | --- | ---: | ---: | ---: | --- |
| `LongMemEval-S` | 500 | 开放问答 | **72.00%**（360/500） | 59.40% | **+12.60 pp** | 上下文 token 少 12.0%、总 prompt token 少 6.7%；`single-session-assistant` 100.0%、`single-session-user` 98.57%、`knowledge-update` 87.18%、`temporal-reasoning` 72.18%（`multi-session` 45.11%、`single-session-preference` 36.67%） |
| `PersonaMem 32k` | 589 | 单选题 | **64.86%**（382/589） | 68.93% | **-4.07 pp** | 上下文 token 少 14.9%；**已知弱项**：在零 LLM / 零向量约束下的开放偏好合成表现偏弱（`suggest_new_ideas` 36.56%，`recalling_the_reasons_behind_previous_updates` 为 85.86%） |

**基准局限说明：** 上述数据基于固定公开数据集与确定性零 LLM / 零向量检索，Phase 2 仅使用单一作答模型（`DeepSeek V4.1 Flash`）且严格关闭 `raw_response` 并限制检索上下文 `<= 4,400` token。固定基准结果不代表跨模型泛化、开放式偏好合成质量或生产环境实际表现。

### 本地合成状态演进验证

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

本地合成检查只验证固定输入下的状态变化与检索行为。更多检查见 [CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) 和[本地验证步骤](CONTRIBUTING.md#run-the-checks)。

## 参与贡献与许可

欢迎按[贡献指南](CONTRIBUTING.md)提交最小复现用例。[开发计划](docs/development-plan.zh-CN.md)列出后续验证方向，[预览版说明](docs/source-preview.md)列出兼容性限制。

Norma 源码采用 [Apache-2.0](LICENSE) 许可。依赖项、内置数据和可选数据源的授权见[第三方声明](THIRD_PARTY.md)。
