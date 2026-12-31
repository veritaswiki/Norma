# Verify a fact against a workspace file · 检查事实所依赖的文件

A file anchor ties a recorded claim to the exact bytes observed when writing it.
This example uses a separate workspace and store. The first projection includes
port `8080`. After the file changes, a checked projection drops the stale claim
with zero store mutations (`ReadOnlyFs`). Reverting the file restores the claim
automatically.

文件锚点把一条声明与写入时的文件内容绑定。第一次投影能看到端口 `8080`。
文件变化后，带检查的投影在只读模式（`ReadOnlyFs`，零写盘）下自动排除过期声明；
恢复原文件内容后自动恢复生效。

Source builds check anchors on projection and inspection by default. Provide the workspace root for reads as well as writes. A missing root leaves file facts unverified. Use `--no-check-anchors` or MCP `check_anchors: false` only for diagnostics. Leases still expire.

源码版投影和检查默认核验锚点，读写都要传工作区根目录。缺失根目录时默认排除无法核验的文件记忆。仅诊断时使用 `--no-check-anchors` 或 MCP 的 `check_anchors: false`，租约仍然生效。

Build the [CLI](../README.md#try-the-cli) first. Run the following in a
fresh Bash session from the repository root with `jq` available.

```bash
(
set -euo pipefail
demo=$(mktemp -d)
trap 'rm -rf -- "$demo"' EXIT
mkdir -m 700 "$demo/workspace" "$demo/store"
printf 'port=8080\n' > "$demo/workspace/service.conf"
norma_demo() { ./target/release/norma --data-dir "$demo/store" "$@"; }

norma_demo claim --space default --slot svc:api.port --value 8080 \
  --trust verified --evidence file:service.conf \
  --anchor-file service.conf --workspace-dir "$demo/workspace" --json \
  | jq -er '.claim.anchors[0].file_digest.blake3_hex'

checked_context() {
  norma_demo project --space default --query 'svc:api port' \
    --workspace-dir "$demo/workspace" --json | jq -er .full_text
}

before=$(checked_context)
printf '%s\n' "$before"
[[ $before == *'svc:api.port = "8080"'* ]]

printf 'port=9090\n' > "$demo/workspace/service.conf"
after=$(checked_context)
printf '%s\n' "$after"
[[ $after != *'svc:api.port'* ]]
)
```

Use the same `--workspace-dir` on both calls and supply a relative path inside
the workspace without `..` or symlinks (intermediate directory symlinks, `..`
traversal, and absolute paths outside `--workspace-dir` are rejected via
component-walk + `lstat` + `stat_fd` TOCTOU verification; MCP file/region
anchors require `workspace_dir` confinement). To avoid false drift when
unrelated lines change elsewhere in a file, add `--region-start <marker>` (and
optional `--region-end <marker>`, supporting `re:` regex prefixes) to record a
`RegionDigest` anchor over only the bounded section. Active-tip anchors are
stat-cached across queries. Regular files are limited to 4 MiB with up to
4,096 distinct paths per probe batch. Claims beyond the cap remain unverified
and are omitted from the default context. Request `include_evidence` to see
the coverage warning. An explicit `--anchor-digest` accepts
64 hexadecimal BLAKE3 digits in either case, optionally prefixed with `b3:`.
An explicit `--anchor-digest` / `anchor_digest` still validates workspace
confinement (rejecting `..`, symlinks, and external paths, with trailing slashes
normalized), and `--region-start` / `region_start` must be non-empty when
provided.

读写两次调用应使用相同的 `--workspace-dir`，并提供工作区内不含 `..` 与符号链接的相对路径（中间目录符号链接、`..` 越界以及工作区外路径都会被逐段校验与 `lstat` + `stat_fd` 拒绝；MCP 文件/区间锚点强制要求 `workspace_dir` 约束）。若只想锁定文件中的特定片段（避免无关注释改动触发误漂移），可附加 `--region-start`（与可选 `--region-end`，支持 `re:` 正则前缀）创建 `RegionDigest` 区间锚点。活跃锚点在多次查询间使用 stat 缓存；单个普通文件上限为 4 MiB，每批最多检查 4,096 个不同路径（超限的记录按未核验处理，默认不投影，可通过 `include_evidence` 查看覆盖告警）。显式 `--anchor-digest` 支持大小写 64 位十六进制 BLAKE3 摘要及可选 `b3:` 前缀。显式 `--anchor-digest` / `anchor_digest` 仍会校验工作区边界（拒绝 `..`、符号链接与外部路径，并规范化末尾斜杠），且提供 `--region-start` / `region_start` 时必须非空。
