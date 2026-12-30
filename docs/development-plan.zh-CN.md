# Norma v2 演进与验收计划

当前源码基线为 **Norma v2（`2.0.0`，纯 Blood `0.0.26`）**，零 `unsafe`、零 FFI，由编译器强制校验 5 个包的能力边界（`norma_core` `caps: []`、`norma_store` `[.Fs, .Clock]`、`norma_mcp` `[.Fs, .Clock, .Stdio]`、`norma_cli` `[.Fs, .Clock, .Env, .Stdio]`、`norma_eval` `[.Fs, .Clock, .Env, .Stdio, .Process]`）。最新已发布二进制预览包仍为 `v0.4.4`（所有发布摘要保持不变，直至新版本单独完成签发流程）。

## 已完成里程碑（v2.0 – v2.2 加固）

1. **因果 Merkle-DAG 与防分裂秘钥防火墙（`norma_core`）**
   - 纯函数 `fold_space`、因果替换（`--causes` / `read_cut_seq`）、无值冲突提示（`!CONFLICT ... => ARBITRATION_REQUIRED`）、`Anc_E0` 跨会话反洗白、无偏内容优先 CRDT 合并（`merge_claim_logs`）、`as_of_ms` 时间旅行回放与作用域格遮蔽。
   - 按需编译 28 类敏感信息脱敏器，支持 `Redactor.redact_claim_payload` 跨 `(slot, payload)` 边界拦截分裂密钥、`snake_case` 复合键名（如 `secret_token`、`stripe_api_key`）及 Go/Blood `:=` 赋值语法。
   - 184 个中英概念同义集（1,708 词条 + 109 双词短语）、双辅音词干还原保护与 SymSpell 编辑距离纠错。
2. **O(1) 增量索引与闭环持久化（`norma_store`）**
   - 3 文件持久化（`norma.log`、分块 zstd v3 `norma.snap`、`norma.blobs`）+ `0700`/`0600` 闭环权限校验、`lazy_lock` + 顺序锁无阻塞只读打开。
   - 增量倒排移除（`unindex_single_doc`）与 `O(K log K + N)` 有序归并（`flush_pending_truths`），彻底消除 >64 次槽位更新时的全量重建悬崖，保证热更新与冷重启 `prefix_hash`/`frontier_hash` 逐位一致。
   - 空间隔离 `idempotency_key`、严格 `StrictReject` 导入/同步安全扫描与标准输出流式导出（`admin export --out -` 支持 JSONL 含 Blob 与 Markdown）。
3. **4 工具扁平 MCP、5 动词 CLI 与 25 门禁验证矩阵（`norma_mcp` / `norma_cli` / `norma_eval`）**
   - 4 个零 `$ref`/`anyOf` 的扁平 Draft 2020-12 JSON Schema 工具（`mem_claim`、`mem_project`、`mem_deref`、`mem_inspect`），支持 32 项 JSON-RPC 2.0 批处理及 RFC 2.0 通知规范校验。
   - 25 项确定性对抗、性能、崩溃与安全门禁（`G01`–`G25`）+ `SimFs` `sim_fs_cut_sweep()` 断电恢复证明 + AMB 适配器与 `memory_eval` 实机回归测试。

## 下一阶段优先级

### 第一阶段 · 发布 v2 多平台二进制预览包与 MCPB

- 在 GitHub Actions 托管的 Linux x86-64 与 macOS Apple Silicon 构建机上使用固定 SHA-256 校验的 Blood `0.0.26` 工具链执行双目录洁净复构（`scripts/package-linux.sh`、`scripts/package-macos.sh`），核对字节一致性与第三方许可文件。
- 使用 `scripts/test-preview.sh`、`scripts/check-release-parity.py --artifacts-dir target --require-workspace-match` 与 `scripts/check-mcp-registry.py --bundle` 验证 4 工具 `.pyz` 与 `.mcpb` 安装、重启恢复和无损卸载。
- **验收**：双平台两次独立构建 SHA-256 完全一致；匿名下载实测通过后，同步更新 `packaging/mcp-registry/server.json`、双语 README、预览说明与 `site/public/index.html`（严禁覆盖已发标签）。

### 第二阶段 · 公开基准集 v2 严公平重评

- 基于升级至 Norma v2 批量 stdio MCP 的 `packaging/amb-adapter` 与 `scripts/memory_eval/`，在固定公开数据集上重跑 Phase 1（`PrecisionMemBench`、`recall-eval` 6 分片、`LegalBench-RAG`）与 Phase 2（`LongMemEval-S`、`PersonaMem 32k`，严格 `NORMA_AMB_RETURN_RAW=0` 且 `max_tokens <= 4,400`）。
- 保留 `v0.4.3` 冻结结果作为历史基线，逐项披露准确率、延迟分位数（p50/p95）、上下文 token 开销及仍存在的弱项。
- **验收**：完整输出 JSONL 逐题回执（`ReceiptWriter`），零 `raw_response` 透传，零默认外部模型依赖。

### 第三阶段 · 离线多智能体 CRDT 同步工作流与领域词表扩展

- 在保持 `norma_core`（`caps: []`）和 `norma_store`（`[.Fs, .Clock]`）绝对无网络能力的前提下，完善基于 `norma admin export` / `norma admin sync` 的多会话离线签名交换工具与示例。
- 在不引入任何外部嵌入服务的前提下，扩展前端、数据工程与云原生排障领域的中英概念同义集，并用合成对抗集检验零误召回与零冲突误报。
- **验收**：改动均通过 `python3 -B scripts/verify-norma.py --tier l3 --include-perf --json` 与独立新鲜视角（Fresh-Eyes）L3 审计。
