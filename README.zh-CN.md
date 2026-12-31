# Norma

**AI 智能体的因果记忆引擎。**

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![许可证](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [官网](https://norma.wiki/?lang=zh) · [English](README.md)

Norma 是面向 AI 智能体的开源、本地优先记忆引擎。它解决的不只是记住信息，而是让智能体知道**什么仍然有效、什么已经变化，以及依据是什么**。

Norma v2 将记忆建模为因果 Merkle-DAG 中的不可变声明（`State = fold(Log)`），把特定作用域内的事实、规则、流程与证据编译为确定性、有严格令牌预算的 `NORM/2` 上下文。默认读取路径无需大模型、向量嵌入服务或 API 密钥。

<a href="https://norma.wiki/?lang=zh"><img src="site/public/assets/norma-social-v2.png" width="640" alt="Norma 因果记忆引擎：不可变声明、因果状态与确定性上下文。" /></a>

[为什么需要 Norma](#为什么需要-norma) · [架构](#架构) · [使用场景](#使用场景) · [当前进展](#当前进展) · [验证证据](#复现实测结果) · [命令行示例](#命令行示例) · [接入 MCP](#接入-mcp) · [开发计划](docs/development-plan.zh-CN.md) · [离线同步](docs/offline-sync.md)

## 为什么需要 Norma

长期运行的智能体不仅面临召回问题：事实会过时、多个来源可能相互矛盾，上下文越长也未必意味着判断越准确。

| 核心问题 | Norma 的解决方式 |
| --- | --- |
| **事实过期** | 通过显式因果替换和撤回，将当前有效状态与历史记录分离。 |
| **证据冲突** | 独立竞争声明保留为冲突状态，输出不含冲突值的仲裁标记，不静默选择其一。 |
| **上下文成本与可追溯性** | 确定性作用域投影、前缀缓存、增量读取和有界按需溯源，在严格令牌预算内提供上下文。 |

## 架构

`不可变声明 → 因果折叠 → 作用域召回与投影 → NORM/2 上下文`

日志保存声明和因果关系。折叠得到当前有效的状态与冲突，投影选出相关信息和证据。用户也可以按时间点回放历史。

![Norma v2 纯 Blood 因果 Merkle-DAG 流水线](docs/architecture.svg)

Norma v2 采用 **Blood 0.0.26** 实现，共 **5 个包**，能力边界由编译器强制校验（`0` `unsafe`、`0` FFI）：

| 包 | 编译器能力 `caps` | 职责 |
| --- | --- | --- |
| `packages/norma_core` | `[]` | 纯函数因果 Merkle-DAG（`fold_space`、`as_of_ms` 时间回放、`Anc_E0` 反洗白、无偏 CRDT `merge_claim_logs`）、按需编译 28 类脱敏器（含跨字段 `redact_claim_payload` 防分裂密钥防火墙）、199 组中英概念同义词与 SymSpell/三元组、`RegionDigest` 区间锚点、作用域格遮蔽与 KV 缓存/增量 `NORM/2` 投影器。 |
| `packages/norma_store` | `[.Fs, .Clock]` | 线性类型 `Store`、`ReadOnlyFs` / `FaultFs` / `MutationCountFs`、3 文件持久化（`norma.log`、分块 zstd v3 `norma.snap`、`norma.blobs`）、按事务获取写锁与共享读锁、支持倒排清理和有序归并的增量索引、stat 缓存锚点与 BM25F/加权图/模糊/概念感知 MMR 召回。 |
| `packages/norma_mcp` | `[.Fs, .Clock, .Stdio]` | 有界 256 KiB NDJSON stdio 循环（防 `SIGPIPE`，支持 32 项 JSON-RPC 2.0 批处理）、进出口密钥防火墙、扁平 Draft 2020-12 Schema 净化器、JSON 工具负载上限（投影 32 KiB，其余工具 16 KiB）与 4 个原生 MCP 工具。 |
| `packages/norma_cli` | `[.Fs, .Clock, .Env, .Stdio]` | 5 个正交子命令（`claim`、`project`、`deref`、`inspect`、`admin`）+ `mcp`，全部只读路径与 `mcp --read-only` 均由 `ReadOnlyFs` 封装并支持子命令级 `--help`。 |
| `packages/norma_eval` | `[.Fs, .Clock, .Env, .Stdio, .Process]` | 真值衰减与 CRDT 基准、G01–G25 对抗与效能门禁（`gates_core.blood`、`gates_strict.blood`）、`std.Tape` 属性测试、`SimFs` `sim_fs_cut_sweep()` 断电崩溃扫描。 |

## 使用场景

- **长期运行的编程智能体：** 跨会话记录仓库事实、决策与流程的变化，并查看记忆依据。
- **本地多智能体协作：** 同步独立更新的声明日志与 Blob，保留未解决冲突并显式仲裁。
- **记忆系统研究与评估：** 复现不依赖模型的真值衰减、检索、收敛及模拟崩溃恢复验证。

**[源码预览版](docs/source-preview.md)**：面向可信单用户机器上的本地 CLI 与 stdio MCP。请使用临时库和合成数据；不支持远程 HTTP/SSE、多租户托管或应用层磁盘加密。参阅[安全与隐私说明](SECURITY.md)和[产品定义](docs/PRODUCT.md)。

## 当前进展

### 源码预览进展 · 2026 年 12 月 30 日

**v2.2 是工程里程碑，工作区版本仍为 `2.0.0`。** 本轮把[检索与多客户端一致性改动](https://github.com/veritaswiki/Norma/commit/cb8c213586d66d88e99e65ebdd51c5c372961728)与 [v2.2 存储、MCP 和评测改动](https://github.com/veritaswiki/Norma/commit/0253aad03eb8d4da2f1b048b7bf42b53d0ac0cf2)合到同一份源码中。

- 记录可按因果关系替换。多客户端同时更新时，先检测过期写入，再保留需要人工仲裁的独立分叉。
- 索引支持增量更新和历史回放。只读进程可以与写入进程共享私有库，离线同步会先检查引用的附件。
- 四个本地 MCP 工具支持写入、投影、溯源和检查。内联附件经脱敏检查后再生成摘要。

此前的主线 CI（[52690429267](https://github.com/veritaswiki/Norma/actions/runs/52690429267) 与 [52696822752](https://github.com/veritaswiki/Norma/actions/runs/52696822752)）均在冻结校验时缺少 `bitmap` 依赖回执。当前构建先校验工具链并获取锁定依赖。2026 年 12 月 30 日，候选提交 `bc47bda`（已纳入主线 `a0d02d4` 及审查后修复）已通过 Linux L3 验证（`31/31`）及托管 macOS `26.6.2`（`Darwin arm64`）双原生构建与客户端/预览测试（仅校验临时签名完整性，未做 Developer ID 签名或 Apple 公证）。合并与发布前仍待完成独立 L3 审查、人工审核、GitHub Actions CI、第二台 Linux 发布主机复构，以及按发布清单完成包核验、签名核验与发布授权。除注明历史基线外，下方合成测试结果来自 `bc47bda`；历史 Rust 成绩单独列出。

**版本边界**　下方下载链接指向已发布的 0.4.4，使用七个工具和 NMG1 存储。本文的 CLI、四工具 MCP 和评测对应 2.0.0 源码。请使用新目录，旧库的处理方法见[兼容性说明](docs/source-preview.md#compatibility-limits)。

## 复现实测结果

### 项目报告的本地 Norma v2 分层验证（`l0`–`l3`）

先按 [CONTRIBUTING.md](CONTRIBUTING.md#run-the-checks) 准备工具链并拉取六个锁定依赖，再运行冻结校验：

```bash
bash scripts/fetch-blood-deps.sh
python3 -B scripts/verify-norma.py --tier l3 --include-perf --include-offline-sync --json
python3 -B -m scripts.memory_eval.domain_recall --check
```

其中 `--include-offline-sync` 为可选的 GnuPG（`gpgconf`、`--assert-signer`）离线同步演练（合计 `34` 项）。不具备 GnuPG 条件时省略该参数，含性能检查共 `33` 项。

或单独运行 `--release` 构建的 `norma-eval`：

```bash
blood build --frozen --release norma_eval.main -o target/release/norma-eval
./target/release/norma-eval --truth-decay-bench --json
./target/release/norma-eval --ultra-strict --json
./target/release/norma-eval --crash-sweep --json
```

下方 Linux 分层验证（`l0`–`l3`）基于 `bc47bda`（2026-12-30）、Blood `0.0.26` Release 构建与合成数据（含可选离线同步共 `31/31`）；托管 macOS 覆盖原生构建、打包与客户端/预览流程，未运行 Mac 全套 L3。详细记录、条件与未完成项见[进度和验收记录](docs/development-plan.zh-CN.md)。

| 检查 | 结果 |
| --- | --- |
| 真实 CLI 和 stdio MCP 进程 | 39 项通过，覆盖并发更新、压缩期间一致性读、逻辑历史幂等与替库失效、结构化 MCP 上限、锚点/租约增量、仲裁、只读、重启、旧格式拒开、分段读取和离线同步 |
| 客户端协议 | AMB 适配器通过 17 项测试（含完整 Fact/Blob 还原与快速失败错误）；在 `bc47bda` 上，隔离 Codex 预览四工具流程已在 Linux 与托管 macOS 上通过 |
| 记忆价值回归 | 精确、锚点、英文改写、中文跨语言各 12/12，硬性检查 6/6 |
| [跨领域检索](docs/domain-recall.md) | 48/48 首条命中且上下文可见，无答案查询 0/16 误召回，预算 256 token |
| [状态回放](docs/domain-recall.md) | 两种投影模式各 360/360，重启后排名和正文一致（`bc47bda`）。`2026-12-29` 历史基线对照：另测 40 条改写，38 条排第一、40 条进入前五 |
| Truth-Decay 和 CRDT | 500 次更新后无过期命中，20 组分叉与合并通过 |
| G01–G25 与模拟断电 | 25/25 通过，21 条 I/O 边界、688 次恢复校验及扩展同句柄 `FaultFs` 矩阵 |
| [Linux 本地候选包](docs/source-preview.md#test-a-local-linux-candidate) | 在 `bc47bda` 上，同一 Linux 主机全新编译器与缓存复构产出 5 个文件逐字节一致（二进制、`.pyz`、`.mcpb` 及两份摘要；第二台发布主机待测）。重启一致性（50 库、8,750 对响应 0 差异）与 4 客户端负载（45 组、45,000 次请求 0 超时/0 丢弃）全部通过 |
| 托管 macOS Apple Silicon | 在 `bc47bda`（2026-12-30，macOS `26.6.2` `Darwin arm64`，Blood `0.0.26`）上：双原生构建预览包逐字节一致，摘要、`codesign --verify --strict`（仅临时签名完整性，未做 Developer ID 签名或 Apple 公证）与 arm64 UUID 通过；41 项客户端+UUID、17 项 AMB（0 跳过，退出码 0）及 Codex CLI `0.180.0` 全流程通过。未跑 Mac 全套 L3 |

### 当前 v2 的记忆决策对照

[本地配对评测](docs/decision-eval.md)让无记忆、预置 Codex 原生摘要、原 v2（`e9647dd`）和修改后的 v2 回答同一组合成问题。L2 使用真实 MCP 校验投影，并离线复算两组模型的选项和各项成本，无需下载模型。下方 PersonaMem 数据仍属历史版本。

### 历史基线 · v0.4.3 固定条件评测（Rust 基线对比 BM25）

保留历史版本基准以便对比（固定公开数据集，Phase 1 零 LLM / 零向量；Phase 2 使用 DeepSeek V4.1 Flash，上下文 `<= 4,400` tok）：

| 基准集 | 题数 | 指标 | Norma v0.4.3 | BM25 | 差值 |
| --- | ---: | --- | ---: | ---: | ---: |
| `PrecisionMemBench` | 77 | 准确率 | **92.21%** | 10.39% | **+81.82 pp** |
| `recall-eval`（6 分片） | 676 | micro `found@8` | **61.98%**（419/676） | 44.97% | **+17.01 pp** |
| `LegalBench-RAG` | 776 | `recall@5` | **32.93%** | 17.15% | **+15.78 pp** |
| `LongMemEval-S` | 500 | 开放问答 | **72.00%**（360/500） | 59.40% | **+12.60 pp** |
| `PersonaMem 32k` | 589 | 单选题 | **64.86%**（382/589） | 68.93% | **-4.07 pp** |

## 命令行示例

从源码构建 Norma 2.0.0 需要 Git、Blood `0.0.26`、Clang 16+、Python 3.11+、Bash 和 `jq`。首次构建需要联网获取锁定依赖。

```bash
git clone https://github.com/veritaswiki/Norma.git
cd Norma
bash scripts/fetch-blood-deps.sh
mkdir -p target/release
blood build --frozen --release norma_cli.main -o target/release/norma
```

以下示例在临时库中替换端口、制造冲突，再把两条分支合并成已核实的值。每次调用都启动新进程，退出后自动清理临时库。

```bash
(
  set -euo pipefail
  store=$(mktemp -d)
  trap 'rm -rf -- "$store"' EXIT
  demo_norma() { ./target/release/norma --data-dir "$store" "$@" --json; }
  demo_port() { demo_norma claim --space default --slot svc:api.port --value "$1" --trust verified --evidence "demo:$1" "${@:2}"; }
  demo_context() { demo_norma project --space default --query 'svc:api port' --max-tokens 256 | jq -r .full_text; }

  old=$(demo_port 8080 | jq -er .claim.id)
  demo_port 9090 --causes "$old" | jq .superseded_ids
  demo_context

  demo_port 7070 | jq -er .conflict_id
  demo_context

  tips=$(demo_norma inspect --space default --contested |
    jq -er '.contested[] | select(.slot == "svc:api.port") | .tip_ids | join(",")')
  merged=$(demo_port 9443 --causes "$tips" | jq -er .claim.id)
  demo_context
  demo_norma deref "$merged" --provenance | jq -r '.provenance[].id'
)
```

三次投影依次显示 `9090`、隐藏分支值的 `!CONFLICT … ARBITRATION_REQUIRED`、`9443`。这里的 `9443` 是示例中已核实的结果。真实冲突要先核实，再把所有当前分支 ID 传给 `--causes`。收到 `stale resurrection blocked` 时，重新投影并核对最新值与 `head_seq`。见[两个客户端交错写入与重启](docs/mcp.md#two-clients-and-a-restart)。

其他原生 v2 命令：`norma deref <id> --provenance --json`、`norma inspect --doctor --json`、`norma project --since-seq <seq>`（因果增量投影）、`norma project --as-of-ms <ms|ISO>`（历史时间点回放）、`norma admin sync <dir-or.jsonl>`（含 Blob 的多智能体 CRDT 收敛）、`norma admin compact`、`norma admin export --format jsonl|markdown --out <path|->`、`norma admin export --format backup --out <directory>`、`norma admin bench`（默认在临时目录运行不污染生产库），以及 `./scripts/package-linux.sh`（确定性 Linux `.pyz` 与 `.mcpb` 打包）。

## 接入 MCP

在本地 stdio MCP 客户端中将命令指向 `target/release/norma`，参数设为 `["--data-dir", "/abs/path/to/store", "mcp"]`（支持 32 项 JSON-RPC 2.0 批处理、`lazy_lock` 多客户端共存、`--read-only` / `chmod 0500` 只读库、`--durability normal|full|bulk` 以及 `--workspace-dir` 锚点边界限制）。Norma v2 仅暴露 **4 个带字段说明与枚举的扁平 Schema 原生工具**：`mem_claim`、`mem_project`、`mem_deref`、`mem_inspect`。详见[可运行 Python 示例](docs/mcp.md)。

源码版客户端请先阅读 [v2 记忆策略](docs/mcp.md#writing-evidence-and-keeping-context)。MCP 写入默认为待核验，可信观察需要明确来源角色与证据。普通查询无匹配时返回空正文，完整作用域内容需要显式请求快照。

## 已发布的二进制预览版（v0.4.4）

**[Linux x86-64 预览版 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)** · [官网交互演示与实拍](https://norma.wiki/?lang=zh) · [安装、接入 Codex 或卸载](docs/linux-preview.md) · [MCP 客户端实测](docs/clients.md)

在 Bash 中运行（需 Python 3.9+、glibc 2.39+、libgcc_s、curl 与 sha256sum），在临时目录中校验并试跑已发布的 `0.4.4` 预览包：

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

**[macOS 苹果芯片版](docs/linux-preview.md#macos)** · `norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`。

**[Linux 原生 MCP 包](docs/linux-preview.md#native-mcp-bundle--原生-mcp-包)** · 支持原生扩展包的客户端可安装 `.mcpb`。

## 会员身份

<a href="https://www.nvidia.com/en-us/startups/"><img src="site/public/assets/nvidia-inception-program-badge.png" alt="NVIDIA Inception Program member badge" width="160" /></a>

Norma 是 [NVIDIA Inception 初创加速计划](https://www.nvidia.cn/startups/)的会员。会员身份不代表 NVIDIA 对产品的认证、背书、赞助或投资。

<sub>© 2025 NVIDIA, the NVIDIA logo, and NVIDIA Inception are trademarks and/or registered trademarks of NVIDIA Corporation in the U.S. and other countries. The badge is a third-party brand asset, not covered by Norma’s Apache-2.0 license. See [NVIDIA badge guidelines](https://design.nvidia.com/partners/inception/nvidia-inception-program/member-badge).</sub>

## 参与贡献与许可

见 [CONTRIBUTING.md](CONTRIBUTING.md)、[AGENTS.md](AGENTS.md) 与 [ROADMAP.md](ROADMAP.md)。源码采用 [Apache-2.0](LICENSE) 许可，第三方声明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
