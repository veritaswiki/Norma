# Norma

[![CI](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/veritaswiki/Norma/actions/workflows/ci.yml) [![许可证](https://img.shields.io/github/license/veritaswiki/Norma)](LICENSE) · [English](README.md)

**Norma 是给 AI 智能体用的本地记忆引擎，能区分事实更新和证据冲突。** Norma v2 采用纯 **Blood**（`0.0.26`）实现的因果 Merkle-DAG 记忆内核（`State = fold(Log)`），**零 `unsafe`、零 FFI**，由编译器严格强制包级能力边界。它将事实、规则、流程和证据编译成不超出预算的确定性 KV 缓存 `NORM/2` 上下文；默认读取路径无需模型、向量嵌入服务或 API 密钥。

API 端口从 `8080` 改成了 `9090`，随后另一个工具又报出 `7070`。智能体该连哪个端口？

- 写入 `9090` 时通过 `--causes` 指明它替换的旧记录 ID：下次投影只会返回 `svc:api.port = "9090"`，不会再读到 `8080`。
- 另一个工具不带因果前驱直接写入 `7070`：DAG 折叠自动识别分叉（`Contested`），输出不含冲突值的 `!CONFLICT ... => ARBITRATION_REQUIRED` 标记，直到包含全部冲突分叉 ID 的合并写入完成仲裁。

[命令行示例](#命令行示例) · [接入 MCP](#接入-mcp) · [架构](#架构) · [复现实测结果](#复现实测结果) · [开发计划](docs/development-plan.zh-CN.md)

**[源码预览版](docs/source-preview.md)**：请在可信的单用户机器上使用临时目录与合成数据试用。导入数据前请阅读[安全与隐私说明](SECURITY.md)。

## 最新开发进展 · 2026 年 12 月 29 日

[v2.1 工程增强提交](https://github.com/veritaswiki/Norma/commit/693dbd9c0e5ddc4beaf8e870fcb9aecb74f297b5) 更新了基于 Blood 的 v2 源码预览（工作区版本 `2.0.0`），并非新的正式发布版本。

- **增量索引与投影：** 增量维护索引、差量上下文、历史时间点回放与活跃锚点缓存。
- **存储与并发：** 分块 v3 快照、并发只读访问、含 Blob 的 CRDT 同步与损坏时拒绝开启。
- **原生 MCP：** 四个扁平 Schema 工具完成声明、投影、溯源和检查，默认读取路径保持本地化且无需模型。

**发布状态：** 目前仅为源码预览。下方 21/21 本地门禁与 720 次模拟崩溃恢复校验为项目报告结果；[干净环境 GitHub Actions](https://github.com/veritaswiki/Norma/actions/runs/52507852019) 在锁定依赖校验阶段停止，尚未执行后续测试，未独立复现这些结果。历史 Rust 基准和已发布的 v0.4.4 二进制包不代表 v2。请使用新建临时库；旧版存储格式不能直接迁移。

### 已发布的二进制预览版（v0.4.4）

**[Linux x86-64 预览版 0.4.4](https://github.com/veritaswiki/Norma/releases/tag/v0.4.4)** · [官网交互演示与实拍](https://norma.wiki/?lang=zh) · [安装、接入 Codex 或卸载](docs/linux-preview.md) · [MCP 客户端实测](docs/clients.md)

在 Bash 中运行（需 Python 3.9+、glibc 2.39+、libgcc_s、curl 与 sha256sum），在临时目录中校验并试跑已发布的 `0.4.4` 预览包：

```bash
(set -eu; d=$(mktemp -d); trap 'rm -rf -- "$d"' EXIT; cd "$d"; f=norma-0.4.4-linux-x86_64.pyz; curl --proto '=https' --proto-redir '=https' -fsSL "https://github.com/veritaswiki/Norma/releases/download/v0.4.4/$f" -o "$f"; echo "86fafc06ccb3762d814fc2a9cb39d973583966969765a8764ffff52f333e33d7  $f" | sha256sum -c -; python3 "$f")
```

**[macOS 苹果芯片版](docs/linux-preview.md#macos)** · `norma-0.4.4-darwin-arm64.pyz` SHA-256 `4b24540e8e3cb5dca5073f7e5c3401c58a3de49a155f2e1c1bb916aad7149c1d`。

**[Linux 原生 MCP 包](docs/linux-preview.md#native-mcp-bundle--原生-mcp-包)** · 支持原生扩展包的客户端可安装 `.mcpb`。

## 命令行示例（Norma v2.0.0 源码构建）

需要 Git、Blood `0.0.26`、Clang 16+、Bash 和 `jq`。

```bash
git clone https://github.com/veritaswiki/Norma.git
cd Norma
blood build --release norma_cli.main -o target/release/norma
```

写入初始观测、执行因果替换，再模拟一个未读取更新的独立分叉写入：

```bash
DATA_DIR=$(mktemp -d)
norma() { ./target/release/norma --data-dir "$DATA_DIR" "$@"; }

old=$(norma claim --space default --slot svc:api.port --value 8080 --trust verified --evidence demo:8080 --json | jq -er .claim.id)
norma claim --space default --slot svc:api.port --value 9090 --trust verified --evidence demo:9090 --causes "$old" --json | jq .superseded_ids
norma project --space default --query 'svc:api port' --max-tokens 256 --json | jq -r .full_text

# 未声明因果前驱的并发写入 -> Contested 冲突分叉
norma claim --space default --slot svc:api.port --value 7070 --trust verified --evidence demo:7070 --json | jq .conflict_id
norma project --space default --query 'svc:api port' --max-tokens 256 --json | jq -r .full_text
```

其他原生 v2 命令：`norma deref <id> --provenance --json`、`norma inspect --doctor --json`、`norma project --since-seq <seq>`（因果增量投影）、`norma project --as-of-ms <ms|ISO>`（历史时间点回放）、`norma admin sync <dir-or.jsonl>`（含 Blob 的多智能体 CRDT 收敛）、`norma admin compact`、`norma admin export --format jsonl|backup|markdown --out <path>`，以及 `./scripts/package-linux.sh`（确定性 Linux `.pyz` 与 `.mcpb` 打包）。

## 接入 MCP

在本地 stdio MCP 客户端中将命令指向 `target/release/norma`，参数设为 `["--data-dir", "/abs/path/to/store", "mcp"]`（支持 `lazy_lock` 多客户端共存、`--read-only` / `chmod 0500` 只读库以及 `--workspace-dir` 锚点边界限制）。Norma v2 仅暴露 **4 个带字段说明与枚举的扁平 Schema 原生工具**：`mem_claim`、`mem_project`、`mem_deref`、`mem_inspect`。详见[可运行 Python 示例](docs/mcp.md)。

## 架构

Norma v2 收敛为 **5 个 Blood 包**，能力边界由编译器强制校验（`0` `unsafe`、`0` FFI）：

| 包 | 编译器能力 `caps` | 职责 |
| --- | --- | --- |
| `packages/norma_core` | `[]` | 纯函数因果 Merkle-DAG（`fold_space`、`as_of_ms` 时间回放、`Anc_E0` 反洗白、CRDT `merge_claim_logs`）、按需编译 28 类脱敏器、中英概念同义集与 SymSpell/三元组、`RegionDigest` 区间锚点、作用域格遮蔽与 KV 缓存/增量 `NORM/2` 投影器。 |
| `packages/norma_store` | `[.Fs, .Clock]` | 线性类型 `Store`、`ReadOnlyFs` / `FaultFs`、3 文件持久化（`norma.log`、分块 zstd v3 `norma.snap`、`norma.blobs`）、`lazy_lock` + 顺序锁并发读、O(1) 增量索引、stat 缓存锚点与 BM25F/加权图/模糊/MMR 召回。 |
| `packages/norma_mcp` | `[.Fs, .Clock, .Stdio]` | 有界 256 KiB NDJSON stdio 循环（防 `SIGPIPE`）、进出口防火墙、紧凑结构化线协议编码（最高 16K 令牌始终合法 JSON）与 4 个扁平 Schema MCP 工具。 |
| `packages/norma_cli` | `[.Fs, .Clock, .Env, .Stdio]` | 5 个正交子命令（`claim`、`project`、`deref`、`inspect`、`admin`）+ `mcp`，全部只读路径由 `ReadOnlyFs` 封装并支持子命令级 `--help`。 |
| `packages/norma_eval` | `[.Fs, .Clock, .Env, .Stdio, .Process]` | 真值衰减与 CRDT 基准、G01–G21 对抗与效能门禁、`std.Tape` 属性测试、`SimFs` `sim_fs_cut_sweep()` 断电崩溃扫描。 |

## 复现实测结果

### 项目报告的本地 Norma v2 分层验证（`l0`–`l3`）

```bash
python3 -B scripts/verify-norma.py --tier l3 --include-perf --json
```

或单独运行 `--release` 构建的 `norma-eval`：

```bash
blood build --release norma_eval.main -o target/release/norma-eval
./target/release/norma-eval --truth-decay-bench --json
./target/release/norma-eval --ultra-strict --json
./target/release/norma-eval --crash-sweep --json
```

| Norma v2.0.0（Blood `0.0.26`）实测门禁 | 实测结果（`--release`） |
| --- | --- |
| 工作区生产代码量（零 `unsafe`、零 FFI） | 5 包合计 **8,214 SLOC**（不含 `norma_eval` 为 `6,489`，`0` 条 lint 告警） |
| 发布二进制体积（`norma`，仅动态链接 `libc.so.6`） | **3.23 MiB**（`3,389,856 B`），支持 `scripts/package-linux.sh` 确定性 `.pyz`/`.mcpb` |
| `verify-memory-value.py`（`exact` / `anchor` / `paraphrase` / `translated` 中→英） | **12/12** · **12/12** · **12/12** · **12/12**（`6/6` 硬门禁全通过） |
| 真值衰减与 CRDT 基准（`500` 次替换、`20` 冲突合并、`25` 反洗白、`10+10` 漂移） | **PASS**（`0` 过期命中、`20/20` 分叉与合并、`0` 漂移写盘） |
| 对抗、OOD、性能与安全门禁（`G01`–`G21`） | **21/21 PASS**（`G08` 1 万条 `proj p99=345us`、`22 MiB RSS`；`G18` 1 万条混合读写 `proj p99=510us`、`inspect p99=4us`、`50` stat 缓存锚点 `p99=1.42ms`、`RegionDigest` 0 误漂移；`G19` OOD/3跳/`as_of_ms`/作用域遮蔽/CRDT Blob；`G20` `since_seq` 增量 + 100% KV 前缀 + 16K MCP 合法 JSON；`G21` 分块 v3 快照 + 0 字节闭环拒开 + 孤儿清理 + `lazy_lock` 只读 + 宿主预言机阻断） |
| `SimFs` `sim_fs_cut_sweep()` 断电崩溃全扫描 + `FaultFs` | **PASS**（`22` 条 I/O 边界、`720` 次崩溃恢复校验、`0` 失败） |
| MCP 原生 4 工具评测（`mem_claim` / `mem_project` / `mem_deref` / `mem_inspect`） | **12/12** 离线回放 + Mock OpenAI 实测通过，零 `$ref`/`anyOf` |

### 历史基线：v0.4.3 严公平评测（Rust 基线对比 BM25）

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

见 [CONTRIBUTING.md](CONTRIBUTING.md)、[AGENTS.md](AGENTS.md) 与 [ROADMAP.md](ROADMAP.md)。源码采用 [Apache-2.0](LICENSE) 许可，第三方声明见 [THIRD_PARTY.md](THIRD_PARTY.md)。
