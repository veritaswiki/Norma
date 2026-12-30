# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![许可证](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [English](README.md)

**Norma 是给 AI 智能体用的本地记忆引擎，能区分事实更新和证据冲突。** Norma v2 采用纯 **Blood**（`0.0.26`）实现的因果 Merkle-DAG 记忆内核（`State = fold(Log)`），**零 `unsafe`、零 FFI**，由编译器严格强制包级能力边界。它将事实、规则、流程和证据编译成不超出预算的确定性 KV 缓存 `NORM/2` 上下文；默认读取路径无需模型、向量嵌入服务或 API 密钥。

API 端口从 `8080` 改成了 `9090`，随后另一个工具又报出 `7070`。智能体该连哪个端口？

- 写入 `9090` 时通过 `--causes` 指明它替换的旧记录 ID：下次投影只会返回 `svc:api.port = "9090"`，不会再读到 `8080`。
- 另一个工具不带因果前驱直接写入 `7070`：DAG 折叠自动识别分叉（`Contested`），输出不含冲突值的 `!CONFLICT ... => ARBITRATION_REQUIRED` 标记，直到包含全部冲突分叉 ID 的合并写入完成仲裁。

[命令行示例](#命令行示例) · [接入 MCP](#接入-mcp) · [架构](#架构) · [复现实测结果](#复现实测结果) · [开发计划](docs/development-plan.zh-CN.md) · [离线同步](docs/offline-sync.md)

**[源码预览版](docs/source-preview.md)**：请在可信的单用户机器上使用临时目录与合成数据试用。导入数据前请阅读[安全与隐私说明](SECURITY.md)。

## 源码预览进展 · 2026 年 12 月 30 日

**v2.2 是工程里程碑，工作区版本仍为 `2.0.0`。** 本轮把[检索与多客户端一致性改动](https://github.com/veritaswiki/Norma/commit/cb8c213586d66d88e99e65ebdd51c5c372961728)与 [v2.2 存储、MCP 和评测改动](https://github.com/veritaswiki/Norma/commit/0253aad03eb8d4da2f1b048b7bf42b53d0ac0cf2)合到同一份源码中。

- 记录可按因果关系替换。多客户端同时更新时，先检测过期写入，再保留需要人工仲裁的独立分叉。
- 索引支持增量更新和历史回放。只读进程可以与写入进程共享私有库，离线同步会先检查引用的附件。
- 四个本地 MCP 工具支持写入、投影、溯源和检查。内联附件经脱敏检查后再生成摘要。

[此前的主线 CI](https://github.com/veritaswiki/Norma/actions/runs/52690429267) 在冻结校验时缺少依赖记录。当前构建先校验工具链并获取锁定依赖。下方数字来自本地合成测试，历史 Rust 成绩单独列出。

**版本边界**　下方下载链接指向已发布的 0.4.4，使用七个工具和 NMG1 存储。本文的 CLI、四工具 MCP 和评测对应 2.0.0 源码。请使用新目录，旧库的处理方法见[兼容性说明](docs/source-preview.md#compatibility-limits)。

### 已发布的二进制预览版（v0.4.4）

**[Linux x86-64 预览版 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)** · [官网交互演示与实拍](https://norma.wiki/?lang=zh) · [安装、接入 Codex 或卸载](docs/linux-preview.md) · [MCP 客户端实测](docs/clients.md)

在 Bash 中运行（需 Python 3.9+、glibc 2.39+、libgcc_s、curl 与 sha256sum），在临时目录中校验并试跑已发布的 `0.4.4` 预览包：

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

**[macOS 苹果芯片版](docs/linux-preview.md#macos)** · `norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`。

**[Linux 原生 MCP 包](docs/linux-preview.md#native-mcp-bundle--原生-mcp-包)** · 支持原生扩展包的客户端可安装 `.mcpb`。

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

## 架构

![Norma v2 纯 Blood 因果 Merkle-DAG 流水线](docs/architecture.svg)

Norma v2 收敛为 **5 个 Blood 包**，能力边界由编译器强制校验（`0` `unsafe`、`0` FFI）：

| 包 | 编译器能力 `caps` | 职责 |
| --- | --- | --- |
| `packages/norma_core` | `[]` | 纯函数因果 Merkle-DAG（`fold_space`、`as_of_ms` 时间回放、`Anc_E0` 反洗白、无偏 CRDT `merge_claim_logs`）、按需编译 28 类脱敏器（含跨字段 `redact_claim_payload` 防分裂密钥防火墙）、199 组中英概念同义词与 SymSpell/三元组、`RegionDigest` 区间锚点、作用域格遮蔽与 KV 缓存/增量 `NORM/2` 投影器。 |
| `packages/norma_store` | `[.Fs, .Clock]` | 线性类型 `Store`、`ReadOnlyFs` / `FaultFs` / `MutationCountFs`、3 文件持久化（`norma.log`、分块 zstd v3 `norma.snap`、`norma.blobs`）、按事务获取写锁与共享读锁、支持倒排清理和有序归并的增量索引、stat 缓存锚点与 BM25F/加权图/模糊/概念感知 MMR 召回。 |
| `packages/norma_mcp` | `[.Fs, .Clock, .Stdio]` | 有界 256 KiB NDJSON stdio 循环（防 `SIGPIPE`，支持 32 项 JSON-RPC 2.0 批处理）、进出口密钥防火墙、扁平 Draft 2020-12 Schema 净化器、JSON 工具负载上限（投影 32 KiB，其余工具 16 KiB）与 4 个原生 MCP 工具。 |
| `packages/norma_cli` | `[.Fs, .Clock, .Env, .Stdio]` | 5 个正交子命令（`claim`、`project`、`deref`、`inspect`、`admin`）+ `mcp`，全部只读路径与 `mcp --read-only` 均由 `ReadOnlyFs` 封装并支持子命令级 `--help`。 |
| `packages/norma_eval` | `[.Fs, .Clock, .Env, .Stdio, .Process]` | 真值衰减与 CRDT 基准、G01–G25 对抗与效能门禁（`gates_core.blood`、`gates_strict.blood`）、`std.Tape` 属性测试、`SimFs` `sim_fs_cut_sweep()` 断电崩溃扫描。 |

## 复现实测结果

### 项目报告的本地 Norma v2 分层验证（`l0`–`l3`）

```bash
python3 -B scripts/verify-norma.py --tier l3 --include-perf --json
python3 -B -m scripts.memory_eval.domain_recall --check
```

或单独运行 `--release` 构建的 `norma-eval`：

```bash
blood build --frozen --release norma_eval.main -o target/release/norma-eval
./target/release/norma-eval --truth-decay-bench --json
./target/release/norma-eval --ultra-strict --json
./target/release/norma-eval --crash-sweep --json
```

本地 Linux 验证使用 Blood `0.0.26` 的 Release 构建，完整命令、环境与限制见[进度和验收记录](docs/development-plan.zh-CN.md)。以下数字来自合成数据。

| 检查 | 结果 |
| --- | --- |
| 真实 CLI 和 stdio MCP 进程 | 26 项通过，覆盖并发更新、仲裁、只读、重启、旧格式拒开、分段读取和离线同步 |
| 客户端协议 | 4 个 v2 工具均通过 Codex 调用与重启读回测试。AMB 适配器通过 11 项测试 |
| 记忆价值回归 | 精确、锚点、英文改写、中文跨语言各 12/12，硬性检查 6/6 |
| [跨领域检索](docs/domain-recall.md) | 48/48 首条命中且上下文可见，无答案查询 0/16 误召回，预算 256 token |
| [状态回放](docs/domain-recall.md) | 两种投影模式各 360/360，重启后排名和正文一致。另测 40 条改写，38 条排第一，40 条进入前五 |
| Truth-Decay 和 CRDT | 500 次更新后无过期命中，20 组分叉与合并通过 |
| G01–G25 与模拟断电 | 25/25 通过，22 条 I/O 边界，共 720 次恢复校验 |
| [Linux 本地候选包](docs/source-preview.md#test-a-local-linux-candidate) | 同工具链独立重建，核对 `.pyz` 和 `.mcpb` 的程序与依赖清单 |

### 历史基线 · v0.4.3 固定条件评测（Rust 基线对比 BM25）

保留历史版本基准以便对比（固定公开数据集，Phase 1 零 LLM / 零向量；Phase 2 使用 DeepSeek V4.1 Flash，上下文 `<= 4,400` tok）：

| 基准集 | 题数 | 指标 | Norma v0.4.3 | BM25 | 差值 |
| --- | ---: | --- | ---: | ---: | ---: |
| `PrecisionMemBench` | 77 | 准确率 | **92.21%** | 10.39% | **+81.82 pp** |
| `recall-eval`（6 分片） | 676 | micro `found@8` | **61.98%**（419/676） | 44.97% | **+17.01 pp** |
| `LegalBench-RAG` | 776 | `recall@5` | **32.93%** | 17.15% | **+15.78 pp** |
| `LongMemEval-S` | 500 | 开放问答 | **72.00%**（360/500） | 59.40% | **+12.60 pp** |
| `PersonaMem 32k` | 589 | 单选题 | **64.86%**（382/589） | 68.93% | **-4.07 pp** |

## 会员身份

<a href="https://www.nvidia.com/en-us/startups/"><img src="site/public/assets/nvidia-inception-program-badge.png" alt="NVIDIA Inception Program member badge" width="160" /></a>

Norma 是 [NVIDIA Inception 初创加速计划](https://www.nvidia.cn/startups/)的会员。会员身份不代表 NVIDIA 对产品的认证、背书、赞助或投资。

<sub>© 2025 NVIDIA, the NVIDIA logo, and NVIDIA Inception are trademarks and/or registered trademarks of NVIDIA Corporation in the U.S. and other countries. The badge is a third-party brand asset, not covered by Norma’s Apache-2.0 license. See [NVIDIA badge guidelines](https://design.nvidia.com/partners/inception/nvidia-inception-program/member-badge).</sub>

## 参与贡献与许可

见 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [ROADMAP.md](ROADMAP.md)。源码采用 [Apache-2.0](LICENSE) 许可，第三方声明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
